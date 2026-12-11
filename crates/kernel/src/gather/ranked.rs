//! Ranked candidate providers: the seam between Gather and anything that
//! ranks items.
//!
//! A filter names a provider; the provider resolves the filter to a ranked list
//! of item ids, best first. Gather then composes that list with every other
//! filter and applies item access to the rows exactly as it does for any other
//! gather, so a provider can only narrow a result, never reveal a row.
//!
//! There is one provider, [`SEMANTIC_PROVIDER`], and it is a plugin. The kernel
//! embeds the filter's text and asks the plugin's `tap_ranked_candidates` to rank
//! the items; the plugin owns the embedding tables and runs the similarity query
//! through the `db.similarity-search` host call. A filter reaches it by the
//! `semantic_similarity` operator or by `{"ranked": "trovato_semantic"}`. With
//! the plugin disabled the provider is not there, and the filter fails loudly.

use super::types::{FilterOperator, QueryDefinition, QueryFilter};
use crate::services::ai_provider::{AiCaller, AiProviderService, KernelAiSource};
use crate::services::vector_store::{PgVectorStore, VectorStore};
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher, UserContext};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::OnceLock;
use trovato_sdk::types::{
    RANKED_CANDIDATES_REQUEST_VERSION, RankedCandidatesRequest, RankedCandidatesResponse,
};
use uuid::Uuid;

/// The name of the semantic provider, which is the name of the plugin that
/// supplies it.
pub const SEMANTIC_PROVIDER: &str = "trovato_semantic";

/// What the usage log records a semantic filter's query embedding as.
const SEMANTIC_SEARCH_USAGE_SOURCE: &str = KernelAiSource::SemanticFilter.entry().0;

/// The tap a provider plugin implements.
pub const RANKED_CANDIDATES_TAP: &str = "tap_ranked_candidates";

/// The most candidates a provider is asked for. A `GATHER_SEMANTIC_SEARCH_MAX`
/// above this is capped here, which bounds the host call's answer.
pub const CANDIDATE_POOL_MAX: u32 = 50_000;

/// Every provider name a filter may name. Whether its plugin is enabled is a
/// run time fact, which [`RankedProviders::get`] answers.
const KERNEL_PROVIDERS: &[&str] = &[SEMANTIC_PROVIDER];

/// What a provider made of one filter.
#[derive(Debug)]
pub enum Candidates {
    /// Item ids, best first. The gather keeps only these rows.
    Ranked(Vec<Uuid>),
    /// Nothing matches, or the provider could not run: the gather lists no rows.
    NoMatch,
    /// The provider stands aside and the gather applies this filter instead.
    Replace(Box<QueryFilter>),
    /// The provider's plugin is not enabled: the gather fails loudly, as for a
    /// name nobody registered.
    Unregistered,
}

/// A boxed future, so the trait stays object safe.
pub type ProviderFuture<'a> = Pin<Box<dyn Future<Output = Candidates> + Send + 'a>>;

/// Resolves a ranked candidate filter to item ids.
pub trait RankedCandidateProvider: Send + Sync {
    /// Resolve `filter`. `network_wide` is the gather's flag of that name.
    fn candidates<'a>(&'a self, filter: &'a QueryFilter, network_wide: bool) -> ProviderFuture<'a>;
}

/// The provider a filter names, or `None` for a filter that is not ranked.
pub fn provider_name(filter: &QueryFilter) -> Option<&str> {
    match &filter.operator {
        FilterOperator::SemanticSimilarity => Some(SEMANTIC_PROVIDER),
        FilterOperator::Ranked(name) => Some(name.as_str()),
        _ => None,
    }
}

/// Whether this is a provider name a filter may use (the plugin may still be
/// disabled, which fails the gather when it runs).
pub fn is_registered(name: &str) -> bool {
    KERNEL_PROVIDERS.contains(&name)
}

/// One message per filter (grouped, and in includes) naming a provider that is
/// not registered. Each names the plugin to enable.
pub fn unregistered_provider_errors(definition: &QueryDefinition) -> Vec<String> {
    let mut errors = Vec::new();
    for filter in definition.all_filters() {
        if let Some(name) = provider_name(filter)
            && !is_registered(name)
        {
            errors.push(unregistered_message(&filter.field, name));
        }
    }
    let mut names: Vec<&String> = definition.includes.keys().collect();
    names.sort();
    for name in names {
        for error in unregistered_provider_errors(&definition.includes[name].definition) {
            errors.push(format!("Include '{name}': {error}"));
        }
    }
    errors
}

/// The message for a filter naming a provider nobody registered.
pub fn unregistered_message(field: &str, name: &str) -> String {
    format!(
        "Filter '{field}' needs the ranked candidate provider '{name}', which is not registered; \
         enable the plugin '{name}'"
    )
}

/// The providers a gather service resolves filters with.
///
/// The one provider, `trovato_semantic`, is a plugin: the kernel embeds the
/// filter's text and hands the vector to the plugin's `tap_ranked_candidates`,
/// which ranks the items from the tables it owns. A plugin that is not
/// enabled has no handler, so the provider is absent and the filter fails the
/// way an unknown provider does.
#[derive(Clone, Default)]
pub struct RankedProviders {
    ai: Option<Arc<AiProviderService>>,
    store: Option<Arc<PgVectorStore>>,
    search_max: u32,
    plugins: Arc<OnceLock<PluginSide>>,
}

/// What reaching a provider plugin takes.
struct PluginSide {
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
}

impl RankedProviders {
    /// The providers: the semantic one, which degrades to no match when `ai`
    /// or `store` is absent. `store` is asked only whether pgvector is there.
    pub fn new(
        ai: Option<Arc<AiProviderService>>,
        store: Option<Arc<PgVectorStore>>,
        search_max: u32,
    ) -> Self {
        Self {
            ai,
            store,
            search_max,
            plugins: Arc::default(),
        }
    }

    /// Bind the tap dispatcher and the request services the provider plugins
    /// are called with. Done once, after the plugins are loaded.
    pub fn bind_plugins(&self, dispatcher: Arc<TapDispatcher>, services: RequestServices) {
        let _ = self.plugins.set(PluginSide {
            dispatcher,
            services,
        });
    }

    /// The dispatcher and services for `name`'s plugin, when it is enabled in
    /// the current scope and implements the tap.
    fn plugin_side(&self, name: &str) -> Option<(Arc<TapDispatcher>, RequestServices)> {
        let side = self.plugins.get()?;
        let implemented = side
            .dispatcher
            .registry()
            .get_handlers(RANKED_CANDIDATES_TAP)
            .iter()
            .any(|handler| handler.plugin.info.name == name);
        implemented.then(|| (side.dispatcher.clone(), side.services.clone()))
    }

    /// Whether `name`'s plugin is there to answer: a filter naming a provider
    /// that is not must reach the loud failure, never be dropped as unanswered.
    pub fn is_available(&self, name: &str) -> bool {
        is_registered(name) && self.plugin_side(name).is_some()
    }

    /// The provider for `name`, or `None` for a name no filter may use. The
    /// provider answers [`Candidates::Unregistered`] when its plugin is not
    /// enabled in the current scope or does not implement the tap.
    pub fn get(&self, name: &str) -> Option<Arc<dyn RankedCandidateProvider>> {
        if !is_registered(name) {
            return None;
        }
        let plugin = self.plugin_side(name);
        Some(Arc::new(SemanticProvider {
            name: name.to_string(),
            ai: self.ai.clone(),
            store: self.store.clone(),
            search_max: self.search_max,
            plugin,
        }))
    }
}

/// The semantic filter: embed the text, ask the plugin to rank.
struct SemanticProvider {
    name: String,
    ai: Option<Arc<AiProviderService>>,
    store: Option<Arc<PgVectorStore>>,
    search_max: u32,
    /// The plugin's dispatcher and services, `None` when the plugin is not
    /// there to ask.
    plugin: Option<(Arc<TapDispatcher>, RequestServices)>,
}

impl SemanticProvider {
    /// Embed the filter's query text and return the ranked candidate item ids
    /// from the plugin, or `None` on any degradation path (no wiring, pgvector
    /// unavailable, no provider, empty text, an error).
    ///
    /// The candidates are the request's blog's items in a `host` scope, and
    /// every blog's for a `network_wide` gather on the network host (hosted
    /// tenancy part 6), the rows the gather itself may show. The kernel's host
    /// call applies that scope, so the plugin cannot widen it.
    async fn ids(
        &self,
        plugin: &(Arc<TapDispatcher>, RequestServices),
        filter: &QueryFilter,
        network_wide: bool,
    ) -> Option<Vec<Uuid>> {
        let (dispatcher, services) = plugin;
        let (Some(ai), Some(store)) = (&self.ai, &self.store) else {
            return None;
        };

        // pgvector unavailable: graceful no-match.
        if !store.is_available().await {
            return None;
        }

        let query_text = filter.value.as_string()?;
        let query_text = query_text.trim();
        if query_text.is_empty() {
            return None;
        }

        let caller = AiCaller::kernel(SEMANTIC_SEARCH_USAGE_SOURCE, false);
        let embedding = match ai.embed(query_text, &caller).await {
            Ok(Some(result)) => result,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!(error = %e, "semantic filter embedding failed; returning no-match");
                return None;
            }
        };

        // Over-fetch the candidate pool (Story 3.4 / D-26): access filtering runs
        // after this cap, so a restricted viewer needs a deeper pool than the
        // historical top-100 to avoid starvation. Bounded by `semantic_search_max`.
        let request = serde_json::to_string(&RankedCandidatesRequest {
            v: RANKED_CANDIDATES_REQUEST_VERSION,
            provider: self.name.clone(),
            vector: embedding.vector,
            model: embedding.model,
            limit: self.search_max.min(CANDIDATE_POOL_MAX),
            network_wide,
        })
        .ok()?;
        let state = RequestState::new(UserContext::background(), services.clone());
        let output = match dispatcher
            .dispatch_to_plugin_outcome(RANKED_CANDIDATES_TAP, &request, &self.name, state)
            .await
        {
            DispatchOutcome::Ok(result) => result.output,
            other => {
                tracing::warn!(
                    provider = %self.name,
                    outcome = ?other,
                    "ranked candidate provider failed; returning no-match"
                );
                return None;
            }
        };
        let answer: RankedCandidatesResponse = match serde_json::from_str(&output) {
            Ok(answer) => answer,
            Err(e) => {
                tracing::warn!(
                    provider = %self.name,
                    error = %e,
                    "ranked candidate provider gave an unreadable answer; returning no-match"
                );
                return None;
            }
        };
        // Ids the plugin made up are only ever ids to narrow by: item access
        // still judges every row the gather lists.
        Some(
            answer
                .ids
                .iter()
                .filter_map(|id| Uuid::parse_str(id).ok())
                .collect(),
        )
    }
}

impl RankedCandidateProvider for SemanticProvider {
    fn candidates<'a>(&'a self, filter: &'a QueryFilter, network_wide: bool) -> ProviderFuture<'a> {
        Box::pin(async move {
            // A provider whose plugin is not there is not registered: the
            // gather fails for an administrator and lists nothing for anyone
            // else, whatever the search switch says.
            let Some(plugin) = &self.plugin else {
                return Candidates::Unregistered;
            };
            // With the search switch off, a semantic filter becomes a keyword
            // search over its text, when it has any.
            if let Some(ai) = &self.ai
                && ai
                    .ai_allowed(crate::services::ai_switch::AiFeature::Search)
                    .await
                    .is_err()
            {
                let mut keyword = filter.clone();
                if keyword
                    .value
                    .as_string()
                    .is_some_and(|text| text.chars().any(char::is_alphanumeric))
                {
                    keyword.operator = FilterOperator::FullTextSearch;
                }
                return Candidates::Replace(Box::new(keyword));
            }
            match self.ids(plugin, filter, network_wide).await {
                Some(ids) if !ids.is_empty() => Candidates::Ranked(ids),
                _ => Candidates::NoMatch,
            }
        })
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A name no filter may use has no provider; a known name always has one,
    /// which answers `Unregistered` while its plugin is not bound.
    #[tokio::test]
    async fn a_known_name_without_its_plugin_is_unregistered() {
        let providers = RankedProviders::new(None, None, 1);
        assert!(providers.get("trovato_no_such_provider").is_none());
        let provider = providers.get(SEMANTIC_PROVIDER).expect("a known name");
        let filter = QueryFilter {
            table_alias: None,
            field: "id".into(),
            operator: FilterOperator::SemanticSimilarity,
            value: super::super::types::FilterValue::String("rust".into()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        };
        assert!(matches!(
            provider.candidates(&filter, false).await,
            Candidates::Unregistered
        ));
    }

    /// With the plugin not there the filter is unregistered whatever the AI
    /// search switch says: it never becomes a keyword search, which would list
    /// rows for a visitor and hide the error from an administrator.
    #[tokio::test]
    async fn a_missing_plugin_is_unregistered_whatever_the_search_switch_says() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/trovato").expect("lazy pool");
        let ai = Arc::new(AiProviderService::new(pool));
        let providers = RankedProviders::new(Some(ai), None, 1);
        assert!(!providers.is_available(SEMANTIC_PROVIDER));
        let provider = providers.get(SEMANTIC_PROVIDER).expect("a known name");
        let filter = QueryFilter {
            table_alias: None,
            field: "id".into(),
            operator: FilterOperator::SemanticSimilarity,
            value: super::super::types::FilterValue::String("rust".into()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        };
        assert!(matches!(
            provider.candidates(&filter, false).await,
            Candidates::Unregistered
        ));
    }
}
