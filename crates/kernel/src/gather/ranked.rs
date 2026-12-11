//! Ranked candidate providers: the seam between Gather and anything that
//! ranks items.
//!
//! A filter names a provider; the provider resolves the filter to a ranked list
//! of item ids, best first. Gather then composes that list with every other
//! filter and applies item access to the rows exactly as it does for any other
//! gather, so a provider can only narrow a result, never reveal a row.
//!
//! The kernel registers one provider, [`SEMANTIC_PROVIDER`], which embeds the
//! filter's text and searches the vector store. A filter reaches it by the
//! `semantic_similarity` operator or by `{"ranked": "trovato_semantic"}`.

use super::types::{FilterOperator, QueryDefinition, QueryFilter};
use crate::services::ai_provider::{AiCaller, AiProviderService, KernelAiSource};
use crate::services::vector_store::{PgVectorStore, VectorStore};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use uuid::Uuid;

/// The name of the kernel's semantic provider, and of the plugin that will
/// supply it once the vector code leaves the kernel.
pub const SEMANTIC_PROVIDER: &str = "trovato_semantic";

/// What the usage log records a semantic filter's query embedding as.
const SEMANTIC_SEARCH_USAGE_SOURCE: &str = KernelAiSource::SemanticFilter.entry().0;

/// Every provider name the kernel registers.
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

/// Whether the kernel registers a provider of this name.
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
#[derive(Clone, Default)]
pub struct RankedProviders {
    providers: HashMap<&'static str, Arc<dyn RankedCandidateProvider>>,
}

impl RankedProviders {
    /// The kernel's providers: the semantic one, which degrades to no match
    /// when `ai` or `store` is absent.
    pub fn kernel(
        ai: Option<Arc<AiProviderService>>,
        store: Option<Arc<PgVectorStore>>,
        search_max: u32,
    ) -> Self {
        let mut providers: HashMap<&'static str, Arc<dyn RankedCandidateProvider>> = HashMap::new();
        providers.insert(
            SEMANTIC_PROVIDER,
            Arc::new(SemanticProvider {
                ai,
                store,
                search_max,
            }),
        );
        Self { providers }
    }

    /// Every registered provider name.
    #[cfg(test)]
    fn names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self.providers.keys().copied().collect();
        names.sort_unstable();
        names
    }

    /// The provider registered under `name`.
    pub fn get(&self, name: &str) -> Option<&Arc<dyn RankedCandidateProvider>> {
        self.providers.get(name)
    }
}

/// The semantic filter: embed the text, search the vector store.
struct SemanticProvider {
    ai: Option<Arc<AiProviderService>>,
    store: Option<Arc<PgVectorStore>>,
    search_max: u32,
}

impl SemanticProvider {
    /// Embed the filter's query text and return the ranked candidate item ids
    /// from pgvector, or `None` on any degradation path (no wiring, pgvector
    /// unavailable, no provider, empty text, an error).
    ///
    /// The candidates are the request's blog's items in a `host` scope, and
    /// every blog's for a `network_wide` gather on the network host (hosted
    /// tenancy part 6), the rows the gather itself may show.
    async fn ids(&self, filter: &QueryFilter, network_wide: bool) -> Option<Vec<Uuid>> {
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
        let tenant = crate::tenant_scope::current()
            .filter(|scope| !(network_wide && scope.network_host))
            .map(|scope| scope.tenant);
        match store
            .similarity_search_for(&embedding.vector, &embedding.model, self.search_max, tenant)
            .await
        {
            Ok(results) => Some(results.into_iter().map(|r| r.item_id).collect()),
            Err(e) => {
                tracing::warn!(error = %e, "semantic similarity_search failed; returning no-match");
                None
            }
        }
    }
}

impl RankedCandidateProvider for SemanticProvider {
    fn candidates<'a>(&'a self, filter: &'a QueryFilter, network_wide: bool) -> ProviderFuture<'a> {
        Box::pin(async move {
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
            match self.ids(filter, network_wide).await {
                Some(ids) if !ids.is_empty() => Candidates::Ranked(ids),
                _ => Candidates::NoMatch,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names validation accepts and the providers that can run are one set.
    #[test]
    fn registered_names_match_the_runtime_registry() {
        let mut declared: Vec<&str> = KERNEL_PROVIDERS.to_vec();
        declared.sort_unstable();
        assert_eq!(declared, RankedProviders::kernel(None, None, 1).names());
    }
}
