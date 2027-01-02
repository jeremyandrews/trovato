//! Gather service for executing queries.
//!
//! Provides high-level query execution with:
//! - Query registration and lookup
//! - Category hierarchy resolution
//! - Exposed filter handling
//! - Result caching

use super::access;
use super::access::GatherAccessConfig;
use super::category_service::CategoryService;
use super::extension::GatherExtensionRegistry;
use super::facet::{FacetAccess, OptionValues};
use super::field_sql::{self, FieldKind};
use super::handlers::is_safe_identifier;
use super::item_links::{ItemLinkFields, MayHold};
use super::paging;
use super::query_builder::{GatherQueryBuilder, SteeredBy, Withheld};
use super::ranked;
use super::registry::Registry;
use super::store::{self, Own};
use super::types::{
    AggregateFunction, ContextualValue, FilterOperator, FilterValue, GatherQuery, GatherResult,
    MAX_GROUP_DEPTH, QueryContext, QueryDefinition, QueryDisplay, QueryFilter,
};
use crate::cache::generation::{CacheKind, bump, bump_tenant};
use crate::content::{
    CATEGORY_TERM_RECORD_TYPE, ContentTypeRegistry, ItemService, RecordTypeRegistry,
};
use crate::file::FileService;
use crate::metrics::{CacheName, Metrics};
use crate::models::UrlAlias;
use crate::models::stage::{LIVE_STAGE_ID, Stage};
use crate::services::ai_provider::AiProviderService;
use crate::services::user::UserService;
use crate::tap::UserContext;
use anyhow::{Context, Result};
use moka::sync::Cache;
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod export;
pub use export::{ExportPlan, ExportRefusal, ExportWindow};

/// Maximum nesting depth for Gather relationship includes.
///
/// Prevents unbounded JOIN chains from plugins writing deep relationship
/// traversals. Depth 0 = no relationships, depth 1 = direct, depth 2 = nested,
/// depth 3 = maximum. Queries exceeding this are truncated silently.
///
/// This is the hard limit. Individual queries can specify a lower `max_depth`
/// in their definition. The `GATHER_MAX_RELATIONSHIP_DEPTH` env var could
/// override this in the future.
const MAX_INCLUDE_DEPTH: u8 = 3;

/// TTL for the distinct-values cache (5 minutes).
const DISTINCT_VALUES_TTL: Duration = Duration::from_secs(300);

/// How long the site's items per page is kept before it is read again, on a
/// server that missed the cache generation bump a save makes.
const SITE_PAGE_SIZE_TTL: Duration = Duration::from_secs(60);

/// Items per page for a gather that names none, on a site that set none.
const DEFAULT_SITE_PAGE_SIZE: u32 = 10;

/// How long a list of choices is not asked for after a view ran out of time on it
/// ([`Refusals`]): each would hold a database connection until it did too.
const REFUSALS_PAUSE: Duration = Duration::from_secs(30);

/// The same after a view that found out more refusals than were known: the next one gets
/// further, and there are few until all are known.
const REFUSALS_SHORT_PAUSE: Duration = Duration::from_secs(5);

/// Maximum entries in the distinct-values cache, and in that of the refusals.
const DISTINCT_VALUES_CAPACITY: u64 = 500;

/// The time for the choices of a page is over ([`FacetAccess::time_left`]).
#[derive(Debug, thiserror::Error)]
#[error("the time for the choices of this page is over")]
struct OutOfTime;

/// What is known of the values of one field under one rule: those no comment holds under
/// it. It can only hide a value a little longer, never show one. An entry is filled in
/// place and never stored again, so nothing in it outlives the entry, nor does an answer
/// that began before the cache was cleared come back after.
#[derive(Debug, Default)]
struct Refusals {
    values: parking_lot::Mutex<HashSet<String>>,
    /// Until when nothing is asked, as a view ran out of time: without another filter
    /// active, and with one, so that no choice of filters empties the list for the rest.
    pause: parking_lot::Mutex<[Option<Instant>; 2]>,
}

impl Refusals {
    fn pausing(&self, filtered: bool) -> bool {
        self.pause.lock()[usize::from(filtered)].is_some_and(|until| Instant::now() < until)
    }

    fn pause(&self, filtered: bool, pause: Duration) {
        self.pause.lock()[usize::from(filtered)] = Some(Instant::now() + pause);
    }

    fn leave_out(&self, values: &mut Vec<String>) {
        let refused = self.values.lock();
        values.retain(|value| !refused.contains(value));
    }

    /// Remember `refused`, up to `limit` in all; whether any was not known.
    fn refuse(&self, refused: Vec<String>, limit: usize) -> bool {
        let mut values = self.values.lock();
        let before = values.len();
        let room = limit.saturating_sub(values.len());
        values.extend(refused.into_iter().take(room));
        values.len() > before
    }
}

/// TTL for [`GatherService::outbound_alias_cache`], a safety net: the cache is
/// also cleared at once when a `url_alias` write bumps `CacheKind::Menus`
/// (`AppState::clear_local_cache`), so this only matters if a bump is missed.
const OUTBOUND_ALIAS_TTL: Duration = Duration::from_secs(300);

/// Maximum entries in [`GatherService::outbound_alias_cache`]: one per gather
/// query that declares a feed and has neither `canonical_url` nor an
/// argument's own route.
const OUTBOUND_ALIAS_CAPACITY: u64 = 500;

// The semantic candidate pool size is `GatherAccessConfig::semantic_search_max` (Story 3.4 /
// D-26 over-fetch): the top-N nearest embeddings become the `id IN (...)`
// candidate set that the gather's own filters/sorts/pagination — and the
// access pass — compose over. No hard cosine-distance cutoff is applied
// (thresholds are model-specific and easy to misconfigure, PF-4 sub-decision 2).

/// What an access checked page tells its pager beyond its rows
/// (`gather/paging.rs`).
struct AccessPaging {
    /// Whether the total is only a lower bound.
    total_is_lower_bound: bool,
    /// The page a "next" link asks for, if any.
    next: Option<u32>,
    /// The `page_at` of a "next" link that asks for this page again.
    retry_at: Option<String>,
    /// `page_at` tokens for the pages around this one.
    page_at: std::collections::BTreeMap<u32, String>,
}

/// What a gather a site is served is, beside what the code ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The catalogue's, which the site has not changed.
    Shipped,
    /// The site's copy of a catalogue gather, which can be put back.
    Changed,
    /// The site's own, of an id no catalogue gather has.
    Own,
}

/// Service for executing Gather queries.
pub struct GatherService {
    pool: PgPool,
    categories: Arc<CategoryService>,
    extensions: Arc<GatherExtensionRegistry>,
    /// Every gather, by site and id ([`super::registry`]).
    ///
    /// Nothing leaves it on a clock: freshness comes from the periodic
    /// background reload (`AppState::new`'s spawned task, which calls
    /// [`Self::reload_from_db`] every [`Self::reload_interval`]) and from the
    /// change every write already makes here. A gather is read on every request
    /// to its route; a cache that could momentarily forget it between two
    /// deliberate updates would 404 a page that is still there (B349).
    registry: parking_lot::RwLock<Registry>,
    /// Cache of the values exposed filters offer (a field's distinct values,
    /// a tag field's tags) per site, item type, field and access rule
    /// ([`FacetAccess`]: the stages and the viewer's grants), so a list is
    /// only ever shared by viewers the same items are open to. The site is
    /// [`crate::tenant_scope::tenant`], `None` outside a `host` mode request.
    distinct_values_cache: Cache<(Option<Uuid>, String), Arc<OptionValues>>,
    /// What is known of the values asked for one by one, by site, type, field and the
    /// viewer's whole rule ([`Self::values_shown`]). Cleared with `distinct_values_cache`.
    refusals_cache: Cache<(Option<Uuid>, String), Arc<Refusals>>,
    /// The outbound URL alias of `/gather/{query_id}`, with the alias row's
    /// own `changed`, per query id, for a feed with no argument home path and
    /// no `canonical_url` ([`Self::outbound_alias_for_gather`]). `None` is
    /// cached too: a query with no alias must not cost a lookup on every
    /// request to its feed. Cleared at once on a `url_alias` write
    /// ([`Self::clear_outbound_alias_cache`]), same as
    /// [`crate::menu::clear_local_config_menus`].
    ///
    /// Keyed by site too, as `distinct_values_cache` is: the alias is the
    /// request's site's own (hosted tenancy part 4).
    outbound_alias_cache: Cache<(Option<Uuid>, String), Option<(String, i64)>>,
    /// Moves on every clear of `outbound_alias_cache`. A lookup notes it before
    /// reading `url_alias` and drops what it stored if it moved meanwhile, so a
    /// read that started before an alias write cannot put the old answer back
    /// after the write cleared the cache.
    outbound_alias_generation: std::sync::atomic::AtomicU64,
    /// Maximum per_page for query execution (from `GATHER_MAX_PAGE_SIZE`).
    max_page_size: u32,
    /// How often the background task reloads the registry
    /// ([`GatherConfig::ttl`], read by [`Self::reload_interval`]).
    reload_interval: Duration,
    /// D-26 over-fetch and backfill bounds for access-filtered pages. Was a set
    /// of process-wide `LazyLock` statics reading the environment on first use;
    /// now an input, so two services in one process can differ.
    access: GatherAccessConfig,
    /// The ranked candidate providers a filter may name (`gather/ranked.rs`).
    ranked_providers: ranked::RankedProviders,
    /// The shared item-access seam (Story 3.4), late-bound because `ItemService`
    /// is constructed after `GatherService` in `AppState`. Set once via
    /// [`Self::set_item_service`]. When unset (a narrow test harness that wires
    /// no item service), gather runs without the post-fetch access pass.
    item_access: OnceLock<Arc<ItemService>>,
    /// The lightweight-record type registry (P11g / D-54), late-bound like
    /// [`Self::item_access`]. When unset or a gather names no `record_type`, every
    /// gather is an Item gather and this is never consulted.
    record_types: OnceLock<Arc<RecordTypeRegistry>>,
    /// Whether a viewer may read an owned vocabulary, late-bound like
    /// [`Self::item_access`]: the answer may need the owner plugin's
    /// `tap_vocabulary_owner_access`, which only `AppState` can dispatch.
    /// When unset (a narrow test harness), an owned vocabulary's terms list
    /// only for someone who may read every vocabulary.
    vocabulary_view: OnceLock<VocabularyViewCheck>,
    /// The user service (B166), late-bound like [`Self::item_access`]: author
    /// resolution needs its cache and its batched `find_many`, and
    /// `UserService` is constructed after `GatherService` in `AppState`. When
    /// unset (a narrow test harness), rows get no `author` key at all, same as
    /// an unwired `item_access` skips the access pass rather than failing.
    users: OnceLock<Arc<UserService>>,
    /// The file service (B337), late-bound like [`Self::users`]: it turns a
    /// File field's stored file into the URL it is served at. When unset (a
    /// narrow test harness), rows get no `files` key.
    files: OnceLock<Arc<FileService>>,
    /// The content types (B207), late-bound like [`Self::item_access`]: a
    /// gather on an item type reads each field through the reader its kind
    /// calls for ([`FieldKind`]), the expression that field's index covers.
    /// Unset (a narrow test harness), every field reads as text, or as a
    /// number when compared with one.
    content_types: OnceLock<Arc<ContentTypeRegistry>>,
    /// Which fields of each item type are read from the copy column and
    /// its indexes, and whether the type's GIN is ready (B207), as
    /// `field_index::served` last reported.
    served: std::sync::RwLock<HashMap<String, super::field_index::ServedFields>>,
    /// Serializes this server's query writes with its reloads. A write holds it
    /// from its database write until `registry` is updated; a reload holds it
    /// from reading the rows until it has applied them. Without it a reload
    /// could read the rows just before a write, then put the old query back
    /// over the new one, or drop a query registered meanwhile.
    writes: tokio::sync::Mutex<()>,
    /// The site's items per page (`site_config.items_per_page`, set at
    /// `/admin/config/site`), for a gather that names no page size of its own.
    /// Read once and kept until the `SiteConfig` cache generation moves or
    /// [`SITE_PAGE_SIZE_TTL`] passes, so a listing costs no query to learn it.
    site_page_size: parking_lot::RwLock<Option<(u32, std::time::Instant)>>,
    /// The most rows a page may hold when a visitor chooses its size
    /// (`site_config.gather_show_all_cap`), kept as `site_page_size` is.
    /// Read only for a gather that offers page sizes.
    site_show_all_cap: parking_lot::RwLock<Option<(u32, std::time::Instant)>>,
    /// Counts hits and misses in `registry` and `distinct_values_cache`.
    metrics: Arc<Metrics>,
    /// The `(record type, field)` pairs a stored gather named without the
    /// record type declaring them, already warned about: the field is dropped
    /// on every run, and logged on the first.
    undeclared_warned: parking_lot::Mutex<HashSet<(String, String)>>,
    /// Called after this server's registry changed (a write, a reload), so the
    /// routes built from it (`routes::live`) are rebuilt at once. Unset until
    /// the server installs its live routes, and in a narrow test harness.
    on_change: OnceLock<Arc<dyn Fn() + Send + Sync>>,
}

/// Resolved context for a lightweight-record gather (P11g / D-54, D-55): the
/// record type name the FR-8 field-access seam dispatches under, the declared
/// published-flag column driving record-level visibility, and the logical-field
/// → physical-target map used to drop denied fields from result rows.
struct RecordContext {
    name: String,
    published_column: Option<String>,
    field_targets: HashMap<String, String>,
    /// The record's structural columns, carried so a star-selected row's
    /// output keys can be renamed to their logical names (see
    /// [`GatherService::rename_record_structural_keys`]) without a second
    /// registry lookup.
    id_column: String,
    title_column: String,
    created_column: String,
    changed_column: String,
    /// The SELECT list that projects a page onto the declared columns, over
    /// the page aliased `t`, when the gather lists no fields and so selects
    /// every column of the table. `None` when it lists fields: each one was
    /// checked as declared, so the builder's own SELECT list is the projection.
    projection: Option<String>,
    /// For a gather that lists fields, `(logical field, result key)` for each
    /// listed field-map entry, so a denied field is removed under the key its
    /// row carries (a listed `fields.` path is a top-level key, not a nested
    /// one).
    listed_keys: Vec<(String, String)>,
}

/// Whether a viewer may read an owned vocabulary: the rule the category API
/// applies (`content::owned_vocabulary::may_view`), handed to the gather
/// service by `AppState` because it may ask the owner's plugin.
pub type VocabularyViewCheck = Arc<
    dyn Fn(
            UserContext,
            crate::models::Category,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
        + Send
        + Sync,
>;

/// Whether an explicit field list (`projection`, physical names, empty for a
/// whole row) left out the term column `key`.
fn term_key_omitted(projection: &[String], key: &str) -> bool {
    !projection.is_empty() && !projection.iter().any(|f| f == key)
}

/// A term row's `category_id` or `slug` for building its URL: the row's own
/// value, or the stored one (`(category_id, slug)`) when the read did not ask
/// for the column. A column the read asked for and the row lacks was withheld
/// by field access and stays withheld: `None`, never the stored value.
fn term_row_text(
    row: &serde_json::Value,
    key: &str,
    projection: &[String],
    stored: Option<&(String, Option<String>)>,
) -> Option<String> {
    if term_key_omitted(projection, key) {
        stored.and_then(|(category, slug)| {
            if key == "slug" {
                slug.clone()
            } else {
                Some(category.clone())
            }
        })
    } else {
        row.get(key).and_then(|v| v.as_str()).map(str::to_string)
    }
}

/// How many `(record type, field)` pairs [`GatherService`] remembers having
/// warned about (see `warn_undeclared_once`).
const UNDECLARED_WARNED_CAP: usize = 1024;

/// The statement timeout a plugin's definition runs under: the raw path's
/// (`host::db`), not the 10 seconds a site's gather gets.
const PLUGIN_STATEMENT_TIMEOUT: &str = "5s";

/// The pseudo-field a lookup by address filters on: the key every item row
/// comes back with (see `resolve_url_filters`).
const URL_FIELD: &str = "url";

/// Whether `filter` is the item URL filter: the base item's `url`, not a
/// column or `exists` relationship of a joined table that is called `url`.
fn is_url_filter(filter: &QueryFilter) -> bool {
    filter.field == URL_FIELD
        && filter.table_alias.is_none()
        && !matches!(
            filter.operator,
            FilterOperator::Exists | FilterOperator::NotExists
        )
}

/// What a plugin-submitted definition may reach, decided by the `query` host
/// from the plugin's allowlist before the definition gets here.
#[derive(Debug, Clone, Default)]
pub struct PluginScope {
    /// The base is one of the plugin's own tables: no viewer, stage, language
    /// or URL.
    pub own_base: bool,
    /// The plugin's own tables the definition joins, allowed as relationship
    /// targets beside the kernel's join tables.
    pub own_tables: Vec<String>,
}

/// How one execution runs: a site's gather, or a plugin's definition.
struct RunScope<'a> {
    timeout: &'static str,
    own_base: bool,
    own_tables: &'a [String],
    /// Whether a tag page may be read by cursor: a site's gather, whose
    /// pages link by cursor. A plugin's definition pages by number, which a
    /// cursor read ignores, so it keeps the counted path.
    by_cursor: bool,
    /// The rows before the first page, which no page shows.
    skip: u32,
    /// How many includes this run is inside of.
    depth: u8,
}

impl RunScope<'static> {
    /// A site's gather: the 10 second timeout it has always had, content base,
    /// the kernel's join tables only.
    const SITE: Self = Self {
        timeout: super::SITE_STATEMENT_TIMEOUT,
        own_base: false,
        own_tables: &[],
        by_cursor: true,
        skip: 0,
        depth: 0,
    };
}

/// The paths a `url` filter names: one for `equals`, each string of `in`.
fn url_filter_paths(filter: &QueryFilter) -> Result<Vec<String>> {
    match (&filter.operator, &filter.value) {
        (FilterOperator::Equals, value) => Ok(value.as_string().into_iter().collect()),
        (FilterOperator::In, FilterValue::List(values)) => {
            Ok(values.iter().filter_map(FilterValue::as_string).collect())
        }
        _ => anyhow::bail!("Query validation failed: a url filter takes equals or in"),
    }
}

/// The item a `/item/{uuid}` path names, if it is one.
fn item_path_id(path: &str) -> Option<Uuid> {
    path.strip_prefix("/item/")
        .and_then(|id| Uuid::parse_str(id).ok())
}

/// The settings [`GatherService`] runs with.
///
/// Grouped rather than passed as three more positional arguments: collaborators
/// stay explicit in [`GatherService::new`], while values that merely come from
/// configuration travel together. `access` used to arrive as process-wide
/// `LazyLock` statics that read the environment on first use, which is what this
/// struct replaces.
#[derive(Debug, Clone, Copy)]
pub struct GatherConfig {
    /// The interval of the periodic registry reload (`CACHE_TTL_GATHER_QUERIES`).
    ///
    /// Not a lifetime for cached queries: [`GatherService`] never expires its
    /// registered queries on a clock (B349). The background task in
    /// `AppState::new` reloads the registry from the database at this interval,
    /// read through [`GatherService::reload_interval`].
    pub ttl: Duration,
    /// Maximum `per_page` a request may ask for (`GATHER_MAX_PAGE_SIZE`).
    pub max_page_size: u32,
    /// D-26 over-fetch and backfill bounds for access-filtered pages.
    pub access: GatherAccessConfig,
}

impl GatherService {
    /// Create a new GatherService.
    ///
    /// `ai_providers` embeds the text of a semantic filter for the plugin that
    /// ranks. Pass `None` in builds without one; semantic filters then degrade
    /// to no-match.
    pub fn new(
        pool: PgPool,
        categories: Arc<CategoryService>,
        extensions: Arc<GatherExtensionRegistry>,
        config: GatherConfig,
        ai_providers: Option<Arc<AiProviderService>>,
        metrics: Arc<Metrics>,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool,
            categories,
            extensions,
            registry: parking_lot::RwLock::default(),
            distinct_values_cache: Cache::builder()
                .max_capacity(DISTINCT_VALUES_CAPACITY)
                .time_to_live(DISTINCT_VALUES_TTL)
                .build(),
            refusals_cache: Cache::builder()
                .max_capacity(DISTINCT_VALUES_CAPACITY)
                .time_to_live(DISTINCT_VALUES_TTL)
                .build(),
            outbound_alias_cache: Cache::builder()
                .max_capacity(OUTBOUND_ALIAS_CAPACITY)
                .time_to_live(OUTBOUND_ALIAS_TTL)
                .build(),
            outbound_alias_generation: std::sync::atomic::AtomicU64::new(0),
            max_page_size: config.max_page_size,
            reload_interval: config.ttl,
            access: config.access,
            ranked_providers: ranked::RankedProviders::new(
                ai_providers,
                config.access.semantic_search_max,
            ),
            item_access: OnceLock::new(),
            writes: tokio::sync::Mutex::new(()),
            site_page_size: parking_lot::RwLock::new(None),
            site_show_all_cap: parking_lot::RwLock::new(None),
            record_types: OnceLock::new(),
            vocabulary_view: OnceLock::new(),
            users: OnceLock::new(),
            files: OnceLock::new(),
            content_types: OnceLock::new(),
            served: std::sync::RwLock::new(HashMap::new()),
            metrics,
            undeclared_warned: parking_lot::Mutex::new(HashSet::new()),
            on_change: OnceLock::new(),
        })
    }

    /// The categories and tags these queries read, as the term screens write
    /// them.
    pub fn categories(&self) -> &CategoryService {
        &self.categories
    }

    /// Call `hook` whenever this server's registry changes: after every
    /// write and every reload (`routes::live` rebuilds its routers there).
    /// The first call wins.
    pub fn set_on_change(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.on_change.set(hook);
    }

    fn changed(&self) {
        if let Some(hook) = self.on_change.get() {
            hook();
        }
    }

    /// What the gather `query_id` is on the request's site, `None` when the site
    /// has none of the id.
    pub fn standing(&self, query_id: &str) -> Option<Standing> {
        let registry = self.registry.read();
        let own = registry.own(crate::tenant_scope::write_tenant(), query_id);
        match (own, registry.shipped(query_id)) {
            (Some(_), Some(_)) => Some(Standing::Changed),
            (Some(_), None) => Some(Standing::Own),
            (None, Some(_)) => Some(Standing::Shipped),
            (None, None) => None,
        }
    }

    /// Whether the request's site gives a copy of its gather `query_id` to each
    /// new site: the main site's choice, false on any other.
    pub fn is_template(&self, query_id: &str) -> bool {
        self.registry
            .read()
            .own(crate::tenant_scope::write_tenant(), query_id)
            .is_some_and(|own| own.template)
    }

    /// The catalogue's gather `query_id`, whatever the request's site has.
    pub fn shipped_query(&self, query_id: &str) -> Option<GatherQuery> {
        self.registry.read().shipped(query_id).cloned()
    }

    /// Every gather split by who is served it: what the live routes are built
    /// from, and what a save is checked against.
    pub fn audiences(&self) -> super::GatherAudiences {
        self.registry.read().audiences()
    }

    /// Every gather of every site, the catalogue's among them: what an index
    /// every site's listings use is decided by.
    pub fn every_query(&self) -> Vec<GatherQuery> {
        self.registry.read().every().cloned().collect()
    }

    /// The gathers the request's site has, each served there or not.
    fn of_this_site(&self, keep: impl Fn(&GatherQuery) -> bool) -> Vec<GatherQuery> {
        self.registry
            .read()
            .of(crate::tenant_scope::write_tenant())
            .filter(|query| keep(query))
            .cloned()
            .collect()
    }

    /// Whether `query`, one of the request's site, is served on its host: see
    /// [`served_here`].
    fn serves(&self, query: &GatherQuery) -> bool {
        served_here(query)
            // A gather of a plugin is absent on a site that does not run the
            // plugin (hosted tenancy part 10), the site's copy of it too.
            && crate::plugin::site_plugins::active_here(&query.plugin)
    }

    /// The site's items per page, for a gather that names none of its own.
    ///
    /// From the cache this service keeps (see `site_page_size`): a database
    /// read at most once per `SITE_PAGE_SIZE_TTL`, and none while it is warm.
    /// A value that is missing, unreadable or zero is the long-standing
    /// default of 10.
    pub async fn site_items_per_page(&self) -> u32 {
        self.site_number(
            &self.site_page_size,
            "items_per_page",
            DEFAULT_SITE_PAGE_SIZE,
        )
        .await
    }

    /// The most rows a page may hold when a visitor chooses its size
    /// ([`page_size`](super::page_size)): 200 unless an administrator chose
    /// another number. Kept as the site's items per page are.
    pub async fn site_show_all_cap(&self) -> u32 {
        use super::page_size::{CAP_SETTING, DEFAULT_CAP, MAX_CAP};
        self.site_number(&self.site_show_all_cap, CAP_SETTING, DEFAULT_CAP)
            .await
            .min(MAX_CAP)
    }

    /// The most rows a page holds when nobody chose its size
    /// (`GATHER_MAX_PAGE_SIZE`).
    pub fn max_page_size(&self) -> u32 {
        self.max_page_size
    }

    /// The whole number above zero stored under `key`, read at most once per
    /// [`SITE_PAGE_SIZE_TTL`] into `kept`; `default` when there is none.
    async fn site_number(
        &self,
        kept: &parking_lot::RwLock<Option<(u32, std::time::Instant)>>,
        key: &str,
        default: u32,
    ) -> u32 {
        if let Some((number, loaded)) = *kept.read()
            && loaded.elapsed() < SITE_PAGE_SIZE_TTL
        {
            return number;
        }
        let stored = crate::models::SiteConfig::get(&self.pool, key)
            .await
            .ok()
            .flatten();
        let number = stored
            .as_ref()
            .and_then(|v| match v {
                serde_json::Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
                serde_json::Value::String(s) => s.trim().parse::<u32>().ok(),
                _ => None,
            })
            .filter(|n| *n > 0)
            .unwrap_or(default);
        *kept.write() = Some((number, std::time::Instant::now()));
        number
    }

    /// Forget the site's items per page and its page size cap, so the next listing reads it again.
    /// Called on a `SiteConfig` cache generation bump and when the site
    /// settings form saves.
    pub fn clear_site_settings(&self) {
        *self.site_page_size.write() = None;
        *self.site_show_all_cap.write() = None;
    }

    /// Late-bind the shared item-access seam (Story 3.4). Called once by
    /// `AppState::new` after `ItemService` is constructed. A second call is a
    /// no-op (the first binding wins), so wiring is idempotent.
    pub fn set_item_service(&self, items: Arc<ItemService>) {
        let _ = self.item_access.set(items);
    }

    /// Late-bind the tap dispatcher and request services the ranked candidate
    /// provider plugins are called with. Called once by `AppState::new` after
    /// the plugins are loaded. Idempotent (first wins).
    pub fn set_ranked_plugins(
        &self,
        dispatcher: Arc<crate::tap::TapDispatcher>,
        services: crate::tap::RequestServices,
    ) {
        self.ranked_providers.bind_plugins(dispatcher, services);
    }

    /// Late-bind the lightweight-record type registry (P11g / D-54). Called once
    /// by `AppState::new` after the registry is built. Idempotent (first wins).
    pub fn set_record_types(&self, record_types: Arc<RecordTypeRegistry>) {
        let _ = self.record_types.set(record_types);
    }

    /// Late-bind the read rule for owned vocabularies, so a `category_term`
    /// gather lists an owned vocabulary to exactly the viewers the category
    /// API shows it to. Called once by `AppState::new`. Idempotent (first
    /// wins).
    pub fn set_vocabulary_view(&self, check: VocabularyViewCheck) {
        let _ = self.vocabulary_view.set(check);
    }

    /// Late-bind the user service (B166), so a row's `author_id` resolves to
    /// a name (and a profile link) through the one cached lookup the item page
    /// and `/api/item` also use. Called once by `AppState::new` after
    /// `UserService` is constructed. Idempotent (first wins).
    pub fn set_user_service(&self, users: Arc<UserService>) {
        let _ = self.users.set(users);
    }

    /// Late-bind the file service (B337), so a row's File fields are given the
    /// URLs their files are served at. Idempotent (first wins).
    pub fn set_file_service(&self, files: Arc<FileService>) {
        let _ = self.files.set(files);
    }

    /// Whether every late binding `AppState` makes after construction is in
    /// place: the item-access seam, the record type registry, the content type
    /// registry (without it every field reads as text, from the document) and
    /// the user service. A caller handed this service before then could read
    /// rows that skipped a seam, so startup checks it before releasing gather
    /// to work that runs concurrently with the rest of startup.
    pub fn late_bindings_complete(&self) -> bool {
        self.item_access.get().is_some()
            && self.record_types.get().is_some()
            && self.content_types.get().is_some()
            && self.users.get().is_some()
    }

    /// Late-bind the content type registry (B207). Idempotent (first wins).
    pub fn set_content_types(&self, content_types: Arc<ContentTypeRegistry>) {
        let _ = self.content_types.set(content_types);
    }

    /// Load `item_type`'s definition into the content type cache if it is
    /// not there, before the sync readers below look at it.
    ///
    /// [`Self::field_kinds`] reads the registry without loading, being sync.
    /// The registry's entries no longer expire on a clock (B332), so a stored
    /// type is normally there; this still covers a type whose row another
    /// server wrote and whose reload has not reached this server yet. When the
    /// registry's cache expired its entries, a gather run after an expiry saw
    /// no field kinds: every field read from `fields` as text, with no index,
    /// and a number compared as text. Each async entry point calls this first.
    async fn load_content_type(&self, item_type: Option<&str>) {
        if let (Some(item_type), Some(types)) = (item_type, self.content_types.get())
            && types.get(item_type).is_none()
            && let Err(e) = types.get_or_load(item_type).await
        {
            tracing::warn!(item_type, error = %e, "loading a content type for Gather failed");
        }
    }

    /// How each field of `item_type` is read in SQL, by field name: empty
    /// when the type is unknown or the registry is not wired.
    pub fn field_kinds(&self, item_type: Option<&str>) -> HashMap<String, FieldKind> {
        self.field_reading(item_type).0
    }

    /// [`Self::field_kinds`], with the names of the fields that hold tags
    /// (the tag page planner's question), from one read of the registry.
    fn field_reading(
        &self,
        item_type: Option<&str>,
    ) -> (HashMap<String, FieldKind>, HashSet<String>) {
        let (Some(item_type), Some(types)) = (item_type, self.content_types.get()) else {
            return (HashMap::new(), HashSet::new());
        };
        types
            .get(item_type)
            .map(|def| {
                let kinds = def
                    .fields
                    .iter()
                    .filter_map(|f| FieldKind::of(f).map(|k| (f.field_name.clone(), k)))
                    .collect();
                let tags = def
                    .fields
                    .iter()
                    .filter(|f| crate::aggregate::tag_index::holds_tags(f))
                    .map(|f| f.field_name.clone())
                    .collect();
                (kinds, tags)
            })
            .unwrap_or_default()
    }

    /// The fields of `item_type` Gather reads from the copy column, and
    /// whether the type's GIN over the whole copy is ready (B207). Empty
    /// until the first [`Self::refresh_served`].
    ///
    /// Only the fields the request's site has of the kind they are copied as: a
    /// site's own type of the name may say a number where the copy holds the
    /// text, which would answer nothing.
    pub fn served(&self, item_type: &str) -> (HashSet<String>, bool) {
        self.served_as(item_type, &self.field_kinds(Some(item_type)))
    }

    /// [`Self::served`] for a caller that has read the site's `kinds`
    /// ([`Self::field_kinds`]) already.
    fn served_as(
        &self,
        item_type: &str,
        kinds: &HashMap<String, FieldKind>,
    ) -> (HashSet<String>, bool) {
        let Some((copied, type_gin)) = self
            .served
            .read()
            .ok()
            .and_then(|map| map.get(item_type).cloned())
        else {
            return (HashSet::new(), false);
        };
        let fields = copied
            .into_iter()
            .filter(|(field, kind)| kinds.get(field) == Some(kind))
            .map(|(field, _)| field)
            .collect();
        (fields, type_gin)
    }

    /// Reload which fields are served from `item_field_index`: after the
    /// field index job changes anything, at startup and on every cron run.
    /// On failure the previous answer stands.
    pub async fn refresh_served(&self) {
        match super::field_index::served(&self.pool).await {
            Ok(map) => {
                if let Ok(mut guard) = self.served.write() {
                    *guard = map;
                }
            }
            Err(e) => tracing::warn!(error = %e, "reading served item fields failed"),
        }
    }

    /// Whether `item_type.field`, as the request's site has it, is served as
    /// `kind` from the copy column with an index ([`Self::served`]).
    fn field_served(&self, item_type: &str, field: &str, kind: FieldKind) -> bool {
        let copied = self.served.read().is_ok_and(|map| {
            map.get(item_type)
                .is_some_and(|(fields, _)| fields.get(field) == Some(&kind))
        });
        copied && self.field_kinds(Some(item_type)).get(field) == Some(&kind)
    }

    /// Whether the list field `field` of `item_type` contains `placeholder`,
    /// on the field's index when it is served (B207).
    fn item_list_contains(&self, item_type: &str, field: &str, placeholder: &str) -> String {
        let served = self.field_served(item_type, field, FieldKind::List);
        super::field_sql::list_contains("item", field, served, placeholder)
    }

    /// The SQL reader of `field` of `kind` on `item`, from the copy when the
    /// field is served (B207).
    fn item_reader(&self, item_type: &str, field: &str, kind: FieldKind) -> String {
        let served = self.field_served(item_type, field, kind);
        field_sql::read("item", field, kind, served)
    }

    /// Save `query` as the request's site's own gather: its own row of the id, or a
    /// new one, which a catalogue gather of the id gives way to on that site
    /// alone. Outside a site's scope it is the main site's.
    pub async fn register_query(&self, query: GatherQuery) -> Result<()> {
        self.register_query_as(query, None).await
    }

    /// [`Self::register_query`], with whether each new site is given a copy
    /// (`template`, the main site's choice). `None` keeps what the row says, and
    /// gives a new gather of the main site to new sites.
    pub async fn register_query_as(
        &self,
        mut query: GatherQuery,
        template: Option<bool>,
    ) -> Result<()> {
        let query_id = query.query_id.clone();

        // Execution refuses an invalid definition wherever it came from; this
        // refuses it earlier, with the rule that failed, instead of storing a
        // gather that can never run.
        let mut errors = Self::validate_definition(&query.definition);
        errors.extend(self.record_field_errors(&query.definition));
        for kind in &query.definition.kinds {
            if crate::content::kind::is_kind_name(kind)
                && !crate::content::kind::kind_exists(&self.pool, kind).await?
            {
                errors.push(format!("Kind '{kind}' is not a registered item kind"));
            }
        }
        if !errors.is_empty() {
            anyhow::bail!(
                "gather query '{query_id}' is invalid: {}",
                errors.join("; ")
            );
        }

        // Held from the write to the cache update; see `writes`.
        let _write = self.writes.lock().await;
        let site = crate::tenant_scope::write_tenant();
        let mut conn = self
            .pool
            .acquire()
            .await
            .context("failed to register query")?;
        let saved = store::save_own_in(&mut conn, site, &query, template, false).await?;
        drop(conn);
        // The copy kept in memory is the row as stored (an update keeps the
        // row's `created` and `plugin`), so the reload this save's bump starts
        // on every server, this one included, reads back the same query: the
        // live routes see nothing changed and build nothing again (BG66a),
        // and a feed's `changed` is the save's from the first build.
        query.created = saved.created;
        query.changed = saved.changed;
        query.plugin = saved.plugin;

        // A canonical URL saved here redirects at once, not at the next reload.
        if self.sync_canonical_redirect(site, &query).await {
            bump(CacheKind::Redirects);
        }

        // Kept in memory, and every other server told to read the site's again.
        self.registry.write().put_own(
            site,
            Own {
                query,
                template: saved.template,
                given: false,
            },
        );
        self.site_changed(site);

        Ok(())
    }

    /// The gathers of `site` changed, here: its routes are built again, every
    /// other server reads them again, and the pages kept for it go.
    fn site_changed(&self, site: Uuid) {
        self.changed();
        bump_tenant(CacheKind::Gather, site);
        crate::edge_cache::purge_of_site(site);
    }

    /// The gather `query_id` as the request's site is served it: its own, else the
    /// catalogue's.
    ///
    /// A network wide gather does not exist on a site's own host in `host`
    /// mode (see [`QueryDefinition::network_wide`]).
    pub fn get_query(&self, query_id: &str) -> Option<GatherQuery> {
        let found = self
            .registry
            .read()
            .get(crate::tenant_scope::write_tenant(), query_id)
            .cloned();
        self.metrics
            .cache_lookup(CacheName::GatherQuery, found)
            .filter(|query| self.serves(query))
    }

    /// List all registered queries (those served on this request's host).
    pub fn list_queries(&self) -> Vec<GatherQuery> {
        self.of_this_site(|query| self.serves(query))
    }

    /// The outbound URL alias of `/gather/{query_id}`, with its row's
    /// `changed`, if one exists: the address a visitor to that gather's page
    /// actually uses, when it has neither an argument home path nor a
    /// `canonical_url` ([`crate::routes::feed`]'s channel link), and the time
    /// to fold into that feed's `Last-Modified` so repointing the link moves
    /// it too.
    ///
    /// Served from the private `outbound_alias_cache` once warm, so a feed request
    /// costs no query beyond the first; a `url_alias` write clears the cache at
    /// once ([`Self::clear_outbound_alias_cache`]), so an alias written after
    /// startup reaches the feed without a restart.
    ///
    /// A lookup that fails answers `None` for this request only and is not
    /// cached: the next request asks the database again rather than serving
    /// the raw gather path until the TTL runs out.
    pub async fn outbound_alias_for_gather(&self, query_id: &str) -> Option<(String, i64)> {
        if let Some(cached) = self
            .outbound_alias_cache
            .get(&(crate::tenant_scope::tenant(), query_id.to_string()))
        {
            return cached;
        }
        let generation = self.outbound_alias_generation();
        let source = format!("/gather/{query_id}");
        match UrlAlias::get_canonical_alias_and_changed(&self.pool, &source).await {
            Ok(alias) => {
                self.remember_outbound_alias(query_id, generation, alias.clone());
                alias
            }
            Err(e) => {
                tracing::warn!(
                    query_id,
                    error = %e,
                    "failed to resolve the outbound alias of a gather's default URL"
                );
                None
            }
        }
    }

    fn outbound_alias_generation(&self) -> u64 {
        self.outbound_alias_generation
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Cache `alias` for `query_id`, as read from `url_alias` by a lookup that
    /// started at `generation`. Stored first and checked after: if the cache
    /// was cleared since the lookup started, the answer may predate the write
    /// that cleared it, so it is dropped again. A clear that comes after the
    /// check removes it anyway.
    fn remember_outbound_alias(
        &self,
        query_id: &str,
        generation: u64,
        alias: Option<(String, i64)>,
    ) {
        let key = (crate::tenant_scope::tenant(), query_id.to_string());
        self.outbound_alias_cache.insert(key.clone(), alias);
        if self.outbound_alias_generation() != generation {
            self.outbound_alias_cache.invalidate(&key);
        }
    }

    /// Drop this server's cache of [`Self::outbound_alias_for_gather`]: what a
    /// `url_alias` write's `CacheKind::Menus` bump does here, alongside
    /// [`crate::menu::clear_local_config_menus`].
    pub fn clear_outbound_alias_cache(&self) {
        self.outbound_alias_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.outbound_alias_cache.invalidate_all();
    }

    /// The registered gather a request path serves, if any.
    ///
    /// Covers every address the kernel serves a gather at by itself:
    /// `/gather/{query_id}`, the query's `canonical_url`, each of its
    /// `display.routes` patterns (a `{name}` segment matches any one segment),
    /// and its feed path. A query string or fragment on `path` is ignored. A URL
    /// alias standing in for one of these is the caller's to resolve first.
    pub fn query_for_path(&self, path: &str) -> Option<GatherQuery> {
        let path = path.split(['?', '#']).next().unwrap_or(path);
        if let Some(query_id) = path.strip_prefix("/gather/")
            && let Some(query) = self.get_query(query_id.trim_end_matches('/'))
        {
            return Some(query);
        }
        let registry = self.registry.read();
        registry
            .of(crate::tenant_scope::write_tenant())
            .filter(|query| self.serves(query))
            .find(|query| {
                query.display.canonical_url.as_deref() == Some(path)
                    || query
                        .display
                        .feed
                        .as_ref()
                        .is_some_and(|feed| feed.path == path)
                    || query
                        .display
                        .routes
                        .iter()
                        .any(|route| route_pattern_matches(&route.path, path))
            })
            .cloned()
    }

    /// The registered gather the kernel serves at exactly `path`: its
    /// `/gather/{query_id}`, or one of its `display.routes` that takes no
    /// parameters. Not its `canonical_url`: that address is served only
    /// through a URL alias to `/gather/{query_id}`, which the caller resolves
    /// first, and without one it answers 404. Unlike [`Self::query_for_path`],
    /// a route with parameters or a feed never matches, so another gather's
    /// parameterised route cannot hide it.
    pub fn page_query_at(&self, path: &str) -> Option<GatherQuery> {
        if let Some(query_id) = path.strip_prefix("/gather/")
            && let Some(query) = self.get_query(query_id)
        {
            return Some(query);
        }
        let registry = self.registry.read();
        registry
            .of(crate::tenant_scope::write_tenant())
            .filter(|query| self.serves(query))
            .find(|query| {
                query
                    .display
                    .routes
                    .iter()
                    .any(|route| route.params.is_empty() && route.path == path)
            })
            .cloned()
    }

    /// The URL of the page that lists items tagged `slug` in `category`: the
    /// path of a gather route whose one parameter maps its path segment through
    /// `tag_category = category` (`/topics/{slug}`), with the slug in place of
    /// the segment. `None` when no route maps the category that way.
    ///
    /// When several routes map one category, the one of the query with the
    /// smallest id, then the shortest path, wins, so the answer does not depend
    /// on the order of the in-memory query cache.
    pub fn tag_url(&self, category: &str, slug: &str) -> Option<String> {
        self.tag_route(category)
            .map(|(path, placeholder)| path.replace(&placeholder, slug))
    }

    /// The page of the term `id`: the route of [`Self::tag_url`], or its Live
    /// alias in `language`. `None` for a term that is not there, has no slug,
    /// or is in a category no route lists: it has no page of its own.
    pub async fn term_page(&self, id: Uuid, language: &str) -> Result<Option<String>> {
        let term: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT category_id, slug FROM category_tag_rows WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .context("failed to read the term's slug")?;
        let Some(page) = term.and_then(|(category, slug)| {
            let slug = slug.filter(|s| !s.trim().is_empty())?;
            self.tag_url(&category, &slug)
        }) else {
            return Ok(None);
        };
        let mut aliases = UrlAlias::canonical_aliases_for_stages(
            &self.pool,
            std::slice::from_ref(&page),
            &[LIVE_STAGE_ID],
            language,
        )
        .await?;
        Ok(Some(aliases.remove(&page).unwrap_or(page)))
    }

    /// The route template and its `{segment}` placeholder that serves the terms
    /// of `category` ([`Self::tag_url`] without the slug substituted), so a
    /// listing of many terms searches the cached routes once.
    fn tag_route(&self, category: &str) -> Option<(String, String)> {
        let registry = self.registry.read();
        registry
            .of(crate::tenant_scope::write_tenant())
            .flat_map(|query| {
                query
                    .display
                    .routes
                    .iter()
                    .filter_map(|route| {
                        let [param] = route.params.as_slice() else {
                            return None;
                        };
                        let placeholder = format!("{{{}}}", param.segment);
                        (param.tag_category.as_deref() == Some(category)
                            && route.path.matches('{').count() == 1
                            && route.path.contains(&placeholder))
                        .then(|| (query.query_id.clone(), route.path.clone(), placeholder))
                    })
                    .collect::<Vec<_>>()
            })
            .min_by(|a, b| (&a.0, a.1.len(), &a.1).cmp(&(&b.0, b.1.len(), &b.1)))
            .map(|(_, path, placeholder)| (path, placeholder))
    }

    /// The item service, once wired ([`Self::set_item_service`]).
    pub(super) fn item_service(&self) -> Option<&Arc<ItemService>> {
        self.item_access.get()
    }

    /// The database pool.
    pub(super) fn db(&self) -> &PgPool {
        &self.pool
    }

    /// Maximum number of distinct values returned by [`Self::fetch_distinct_values`].
    pub const DISTINCT_VALUES_LIMIT: usize = 200;

    /// The most values that are asked for one by one, in order, for a list whose viewer may
    /// not be shown all of them ([`FacetAccess`]).
    const CANDIDATES_LIMIT: usize = 1_000;

    /// `values`, read one past [`Self::DISTINCT_VALUES_LIMIT`], cut to it.
    fn option_values(mut values: Vec<String>) -> OptionValues {
        let more = values.len() > Self::DISTINCT_VALUES_LIMIT;
        values.truncate(Self::DISTINCT_VALUES_LIMIT);
        OptionValues { values, more }
    }

    /// The cache key of the options `field` of `item_type` has under `access`,
    /// or `None` when they must not be cached ([`FacetAccess::shareable`]).
    /// The whole rule is in the key: two viewers read one entry only when the
    /// same items are open to both.
    fn options_cache_key(
        what: &str,
        item_type: &str,
        field: &str,
        access: &FacetAccess,
    ) -> Option<(Option<Uuid>, String)> {
        let (rows, shareable) = access.rows_by([field.strip_prefix("fields.").unwrap_or(field)]);
        shareable.then(|| Self::cache_key_of(what, item_type, field, &rows))
    }

    /// The key of a list read by `rows` on the request's site.
    fn cache_key_of(
        what: &str,
        item_type: &str,
        field: &str,
        rows: &str,
    ) -> (Option<Uuid>, String) {
        (
            crate::tenant_scope::tenant(),
            format!("{what}::{item_type}::{field}::{rows}"),
        )
    }

    /// Of the values comments hold in `key`, those one comment the viewer is shown holds,
    /// under `access` and the other active filters (`eq_scope`, `tag_scope`): at most
    /// `limit` and one more, in order. `tags` reads the elements of a list and not one
    /// value.
    ///
    /// The values are read over the comments of the type and the site, which the viewer
    /// need not be shown, and kept as a shareable list is when no filter is active. Each
    /// is then asked for under the whole rule, and the first comment that holds it ends
    /// the question. A value no comment holds costs a read of them all, so it is remembered
    /// ([`Refusals`]) and not asked for again; that one may be seen never is. What is read first leaves this function in no answer, error or log.
    #[allow(clippy::too_many_arguments)] // each is a distinct input of one question
    async fn values_shown(
        &self,
        item_type: &str,
        key: &str,
        tags: bool,
        eq_scope: &[(String, String)],
        tag_scope: &[(String, Vec<String>)],
        access: &FacetAccess,
        limit: Option<usize>,
    ) -> Result<Vec<String>> {
        let of_type = if item_type.is_empty() {
            "TRUE".to_string()
        } else {
            format!("type = '{item_type}'")
        };
        // (`scope` has the site's filter too.)
        let (scope, binds) = self.facet_scope_sql(item_type, eq_scope, tag_scope);
        let fields: Vec<&str> = Self::facet_fields(key, eq_scope, tag_scope).collect();
        let (list, text) = (
            self.item_reader(item_type, key, FieldKind::List),
            self.item_reader(item_type, key, FieldKind::Text),
        );
        let values_of = |rows: &str| {
            if tags {
                Self::tags_sql(&list, &of_type, &format!("{rows}{scope}"))
            } else {
                let rows = format!("{rows}{scope}");
                self.distinct_sql(item_type, key, &rows, Self::CANDIDATES_LIMIT + 1)
            }
        };

        if access.time_left().is_some_and(|left| left.is_zero()) {
            return Err(OutOfTime.into());
        }
        let filtered = !(eq_scope.is_empty() && tag_scope.is_empty());
        // Of the rule without the other filters, which only narrow it: what nothing holds
        // under it, nothing holds under them.
        let what = if tags {
            "tags refused"
        } else {
            "values refused"
        };
        let known_key = Self::cache_key_of(what, item_type, key, &access.option_rows([key]));
        let known = self.refusals_cache.get_with(known_key, Arc::default);
        if known.pausing(filtered) {
            return Ok(Vec::new());
        }

        let asked = async {
            let rows = access.candidate_rows(fields.iter().copied());
            // The filters are the request's: lists under them would fill the cache.
            let cache_key = (!filtered).then(|| {
                let what = if tags { "tags asked" } else { "values asked" };
                Self::cache_key_of(what, item_type, key, &rows)
            });
            let candidates = match self.cached_options(cache_key.as_ref()) {
                Some(cached) => cached,
                None => {
                    let read = self.read_options(access, values_of(&rows), &binds);
                    let mut values = read.await?;
                    if !tags && values.len() > Self::CANDIDATES_LIMIT {
                        values.truncate(Self::CANDIDATES_LIMIT);
                        tracing::warn!(
                            item_type,
                            field = key,
                            limit = Self::CANDIDATES_LIMIT,
                            "a filter's field has more values than are asked for; \
                             those after the limit are offered to nobody"
                        );
                    }
                    let read = Arc::new(OptionValues {
                        values,
                        more: false,
                    });
                    if let Some(cache_key) = cache_key {
                        self.distinct_values_cache.insert(cache_key, read.clone());
                    }
                    read
                }
            };
            // The viewer's own, which nobody else is told of, are kept nowhere.
            let mut asked = candidates.values.clone();
            if let Some(own) = access.own_rows(fields.iter().copied()) {
                let own = self.read_options(access, values_of(&own), &binds).await?;
                let before = asked.len();
                asked.extend(own.into_iter().filter(|v| !candidates.values.contains(v)));
                if asked.len() > before {
                    let mut tx = self.begin_options(access).await?;
                    asked = sqlx::query_scalar("SELECT v FROM unnest($1::text[]) AS v ORDER BY 1")
                        .bind(&asked)
                        .fetch_all(&mut *tx)
                        .await
                        .map_err(Self::options_error)?;
                }
            }
            anyhow::Ok(asked)
        };
        let mut asked = match asked.await {
            Ok(asked) => asked,
            Err(e) => {
                if e.is::<OutOfTime>() {
                    known.pause(filtered, REFUSALS_PAUSE);
                }
                return Err(e);
            }
        };
        known.leave_out(&mut asked);

        let holds = if tags {
            format!("{list} ? o.v")
        } else {
            format!("{text} = o.v")
        };
        let rows = access.option_rows(fields);
        let (time, values) = (binds.len() + 1, binds.len() + 2);
        // The statement looks at the clock before each question, which a `CASE` asks only
        // then: one that the database cancels tells nothing of the values before.
        let sql = format!(
            "SELECT o.v, CASE WHEN clock_timestamp() < \
                statement_timestamp() + ${time}::bigint * interval '1 millisecond' \
             THEN (SELECT 1 FROM item WHERE {of_type} AND {holds}{rows}{scope} LIMIT 1) \
               IS NOT NULL END \
             FROM unnest(${values}::text[]) AS o(v)"
        );
        let most = limit.map_or(Self::CANDIDATES_LIMIT, |limit| limit + 1);
        let mut shown = Vec::new();
        let (mut over, mut further) = (false, false);
        for part in asked.chunks(most) {
            let answers = match self.ask_options(access, &sql, &binds, part).await {
                Ok(answers) => answers,
                Err(e) if e.is::<OutOfTime>() => {
                    over = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            let mut refused = Vec::new();
            for (value, answer) in answers {
                match answer {
                    Some(true) => shown.push(value),
                    Some(false) => refused.push(value),
                    None => over = true,
                }
            }
            if !filtered {
                further |= known.refuse(refused, Self::CANDIDATES_LIMIT);
            }
            if over || limit.is_some_and(|limit| shown.len() > limit) {
                break;
            }
        }
        if let Some(limit) = limit {
            shown.truncate(limit + 1);
        }
        if over {
            known.pause(
                filtered,
                if further {
                    REFUSALS_SHORT_PAUSE
                } else {
                    REFUSALS_PAUSE
                },
            );
            tracing::warn!(
                item_type,
                field = key,
                "the time for a filter's choices is over; it offers those found before"
            );
        }
        Ok(shown)
    }

    /// For each of `values`, in order, whether `sql` finds it, or nothing for those the
    /// time of `access`'s lists was too short for. The last third of it is for the question
    /// being asked when the rest is over.
    async fn ask_options(
        &self,
        access: &FacetAccess,
        sql: &str,
        binds: &[String],
        values: &[String],
    ) -> Result<Vec<(String, Option<bool>)>> {
        let mut tx = self.begin_options(access).await?;
        let left = access.time_left().unwrap_or(super::facet::EACH_RULE_TIME);
        let mut query = sqlx::query_as(AssertSqlSafe(sql.to_string()));
        for value in binds {
            query = query.bind(value);
        }
        query
            .bind(i64::try_from(left.as_millis() * 2 / 3)?)
            .bind(values)
            .fetch_all(&mut *tx)
            .await
            .map_err(Self::options_error)
    }

    /// A transaction whose statements end when the time of `access`'s lists does. No
    /// connection is taken, nor waited for, past it.
    async fn begin_options(
        &self,
        access: &FacetAccess,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let Some(left) = access.time_left() else {
            return self.pool.begin().await.context("failed to begin");
        };
        if left.is_zero() {
            return Err(OutOfTime.into());
        }
        let mut tx = tokio::time::timeout(left, self.pool.begin())
            .await
            .map_err(|_| OutOfTime)?
            .context("failed to begin")?;
        // Zero is no limit to the database.
        let left = access.time_left().map_or(0, |left| left.as_millis());
        if left == 0 {
            return Err(OutOfTime.into());
        }
        sqlx::query(AssertSqlSafe(format!(
            "SET LOCAL statement_timeout = '{left}ms'"
        )))
        .execute(&mut *tx)
        .await
        .context("failed to set the time limit")?;
        Ok(tx)
    }

    /// The values `sql` reads with `binds`, in the time of `access`'s lists.
    async fn read_options(
        &self,
        access: &FacetAccess,
        sql: String,
        binds: &[String],
    ) -> Result<Vec<String>> {
        let mut tx = self.begin_options(access).await?;
        let mut query = sqlx::query_scalar(AssertSqlSafe(sql));
        for value in binds {
            query = query.bind(value);
        }
        query.fetch_all(&mut *tx).await.map_err(Self::options_error)
    }

    /// What a statement of an option list failed by, in words for the log, which the
    /// database's own could bring a value into.
    fn options_error(error: sqlx::Error) -> anyhow::Error {
        let code = error.as_database_error().and_then(|e| e.code());
        match code.as_deref() {
            Some("57014") => OutOfTime.into(),
            Some(code) => anyhow::anyhow!("failed to read the choices ({code})"),
            None => anyhow::anyhow!("failed to read the choices"),
        }
    }

    /// The distinct values of `key` of the items of `item_type` that `rows` admits, in
    /// order, at most `limit`.
    fn distinct_sql(&self, item_type: &str, key: &str, rows: &str, limit: usize) -> String {
        let reader = self.item_reader(item_type, key, FieldKind::Text);
        if self.field_served(item_type, key, FieldKind::Text) {
            // A walk down the field's index, one step per distinct value: each
            // step finds the next value above the last that an item the viewer
            // may open holds, so a field with 12 values costs 12 index probes,
            // not a read of every item.
            format!(
                "WITH RECURSIVE o(v) AS ( \
                   (SELECT {reader} FROM item WHERE type = '{item_type}'{rows} \
                      AND {reader} > '' ORDER BY 1 LIMIT 1) \
                   UNION ALL \
                   SELECT (SELECT {reader} FROM item WHERE type = '{item_type}'{rows} \
                             AND {reader} > o.v ORDER BY 1 LIMIT 1) \
                   FROM o WHERE o.v IS NOT NULL) \
                 SELECT v FROM o WHERE v IS NOT NULL LIMIT {limit}"
            )
        } else {
            format!(
                "SELECT DISTINCT {reader} \
                 FROM item \
                 WHERE type = '{item_type}'{rows} \
                   AND {reader} IS NOT NULL \
                   AND {reader} <> '' \
                 ORDER BY 1 \
                 LIMIT {limit}"
            )
        }
    }

    /// The distinct elements of `list`, a reader of `item`, over the items `of_type`
    /// that `rows` admits.
    fn tags_sql(list: &str, of_type: &str, rows: &str) -> String {
        format!(
            "SELECT DISTINCT t.value \
             FROM item \
             CROSS JOIN LATERAL jsonb_array_elements_text(\
                CASE WHEN jsonb_typeof({list}) = 'array' THEN {list} ELSE '[]'::jsonb END\
             ) AS t(value) \
             WHERE {of_type}{rows}"
        )
    }

    /// The cached options under `key`, when there is a key and an entry.
    fn cached_options(&self, key: Option<&(Option<Uuid>, String)>) -> Option<Arc<OptionValues>> {
        self.metrics.cache_lookup(
            CacheName::GatherDistinct,
            self.distinct_values_cache.get(key?),
        )
    }

    /// Fetch distinct non-empty values for a field within an item type, from
    /// the items `access` admits.
    ///
    /// Only JSONB fields (path prefix `"fields."`) are supported. Returns an
    /// empty list for unrecognised or unsafe field names.
    ///
    /// Results are capped at [`Self::DISTINCT_VALUES_LIMIT`], and
    /// [`OptionValues::more`] says when the cap cut any.
    ///
    /// **Access:** every value is held by at least one item the viewer may
    /// open on the request's stages: `access` ([`Self::facet_access`]) is the
    /// stage filter, group predicate and site rule the results are read by.
    /// A list is cached for `DISTINCT_VALUES_TTL` (5 min) under the site, the
    /// type, the field and that whole rule, and not at all when group
    /// memberships or a plugin's answers shaped it. So a value whose last
    /// visible item was just hidden can stay listed for up to that long to
    /// viewers who share the rule, on a cached list.
    pub async fn fetch_distinct_values(
        &self,
        source_field: &str,
        item_type: &str,
        access: &FacetAccess,
    ) -> Result<Arc<OptionValues>> {
        self.load_content_type(Some(item_type)).await;
        if item_type.is_empty() {
            tracing::debug!(
                source_field,
                "dynamic_options widget has no item_type; \
                 distinct values query skipped (would return nothing)"
            );
            return Ok(Arc::default());
        }

        // Per site in `host` mode: the values are the site's own items'.
        let tenant = crate::tenant_scope::sql_filter("tenant_id");
        let cache_key = Self::options_cache_key("values", item_type, source_field, access);
        if let Some(cached) = self.cached_options(cache_key.as_ref()) {
            return Ok(cached);
        }

        // Only JSONB paths (e.g. "fields.field_country") are supported.
        let Some(jsonb_key) = source_field.strip_prefix("fields.") else {
            return Ok(Arc::default());
        };

        // Validate the key and the type: both are written into the SQL as
        // literals, so the reader is the one its index covers and the type
        // proves that index's partial predicate.
        if !is_valid_field_name(jsonb_key) || !is_safe_identifier(item_type) {
            return Ok(Arc::default());
        }

        if access.asks_each() {
            let limit = Some(Self::DISTINCT_VALUES_LIMIT);
            let shown = self.values_shown(item_type, jsonb_key, false, &[], &[], access, limit);
            return Ok(Arc::new(Self::option_values(shown.await?)));
        }

        let rows = access.option_rows([jsonb_key]);
        let limit = Self::DISTINCT_VALUES_LIMIT + 1;
        let sql = self.distinct_sql(item_type, jsonb_key, &format!("{tenant}{rows}"), limit);
        let values: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .context("failed to fetch distinct field values")?;

        let options = Arc::new(Self::option_values(values));
        if let Some(key) = cache_key {
            self.distinct_values_cache.insert(key, options.clone());
        }
        Ok(options)
    }

    /// Build scope conditions for faceted-option queries.
    ///
    /// Walks `all_exposed` and, for each filter whose field differs from
    /// `exclude_field` and has an active value in `active`, produces either:
    ///
    /// - An equality condition `(jsonb_key, string_value)` for `Equals` filters.
    /// - A tag-membership condition `(jsonb_key, uuid_strings)` for
    ///   `HasTagOrDescendants` filters (the tag hierarchy is expanded here).
    ///
    /// Returns `(equals_scope, tag_scope)`.
    async fn build_facet_scope(
        &self,
        all_exposed: &[QueryFilter],
        exclude_field: &str,
        active: &HashMap<String, FilterValue>,
    ) -> Result<(Vec<(String, String)>, Vec<(String, Vec<String>)>)> {
        let mut eq_scope: Vec<(String, String)> = Vec::new();
        let mut tag_scope: Vec<(String, Vec<String>)> = Vec::new();

        for filter in all_exposed {
            if !filter.exposed || filter.field == exclude_field {
                continue;
            }
            let Some(active_value) = active.get(&filter.field) else {
                continue;
            };
            // Only JSONB paths (e.g. "fields.field_country") are supported.
            let Some(jsonb_key) = filter.field.strip_prefix("fields.") else {
                continue;
            };
            if !is_valid_field_name(jsonb_key) {
                continue;
            }
            match filter.operator {
                FilterOperator::Equals => {
                    if let Some(s) = active_value.as_string() {
                        eq_scope.push((jsonb_key.to_string(), s));
                    }
                }
                FilterOperator::HasTagOrDescendants => {
                    if let Some(tag_id) = active_value.as_uuid() {
                        let ids = self.categories.get_tag_with_descendants(tag_id).await?;
                        let id_strings: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                        if !id_strings.is_empty() {
                            tag_scope.push((jsonb_key.to_string(), id_strings));
                        }
                    }
                }
                _ => {
                    // Other operators (GreaterOrEqual, IsNotNull, etc.) are not
                    // used as exposed filters in current schemas; skip them.
                }
            }
        }

        Ok((eq_scope, tag_scope))
    }

    /// Fetch distinct values for `source_field` constrained by other active
    /// filters, from the items `access` admits (as [`Self::fetch_distinct_values`]).
    ///
    /// Falls back to the cached [`Self::fetch_distinct_values`] when no scope conditions
    /// apply (initial page load with no active selections). Runs a live uncached
    /// query when other filters are active so option lists stay consistent with
    /// the current result set.
    pub async fn fetch_faceted_distinct_values(
        &self,
        source_field: &str,
        item_type: &str,
        all_exposed: &[QueryFilter],
        exclude_field: &str,
        active: &HashMap<String, FilterValue>,
        access: &FacetAccess,
    ) -> Result<Arc<OptionValues>> {
        self.load_content_type(Some(item_type)).await;
        let (eq_scope, tag_scope) = self
            .build_facet_scope(all_exposed, exclude_field, active)
            .await?;

        if eq_scope.is_empty() && tag_scope.is_empty() {
            return self
                .fetch_distinct_values(source_field, item_type, access)
                .await;
        }

        if item_type.is_empty() || !is_safe_identifier(item_type) {
            return Ok(Arc::default());
        }

        let Some(jsonb_key) = source_field.strip_prefix("fields.") else {
            return Ok(Arc::default());
        };
        if !is_valid_field_name(jsonb_key) {
            return Ok(Arc::default());
        }

        if access.asks_each() {
            let limit = Some(Self::DISTINCT_VALUES_LIMIT);
            let shown = self.values_shown(
                item_type, jsonb_key, false, &eq_scope, &tag_scope, access, limit,
            );
            return Ok(Arc::new(Self::option_values(shown.await?)));
        }

        // Every key is validated by is_valid_field_name and the type by
        // is_safe_identifier, so both are written in as literals: the readers
        // are then the expressions the fields' indexes cover.
        let reader = self.item_reader(item_type, jsonb_key, FieldKind::Text);
        let (scope, binds) = self.facet_scope_sql(item_type, &eq_scope, &tag_scope);
        let read = Self::facet_fields(jsonb_key, &eq_scope, &tag_scope);
        let rows = access.option_rows(read);

        // With the field indexed and its whole option list known (no
        // more values than the cap), ask once per option whether any item in scope
        // has it. Each question stops at its first match and is answered from
        // an index, the option's or a scope field's, whichever the planner
        // finds cheaper; the alternative reads every item in scope.
        if self.field_served(item_type, jsonb_key, FieldKind::Text) {
            let options = self
                .fetch_distinct_values(source_field, item_type, access)
                .await?;
            if !options.more {
                let n = binds.len() + 1;
                let sql = format!(
                    "SELECT o.v FROM unnest(${n}::text[]) WITH ORDINALITY AS o(v, i) \
                     WHERE EXISTS (SELECT 1 FROM item \
                       WHERE type = '{item_type}'{rows} \
                         AND {reader} = o.v{scope}) \
                     ORDER BY o.i"
                );
                let mut q = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql));
                for value in binds {
                    q = q.bind(value);
                }
                let values = q
                    .bind(&options.values)
                    .fetch_all(&self.pool)
                    .await
                    .context("failed to fetch faceted distinct values")?;
                return Ok(Arc::new(Self::option_values(values)));
            }
        }

        let sql = format!(
            "SELECT DISTINCT {reader} \
             FROM item \
             WHERE type = '{item_type}'{rows} \
               AND {reader} IS NOT NULL \
               AND {reader} <> ''{scope} \
             ORDER BY 1 LIMIT {}",
            Self::DISTINCT_VALUES_LIMIT + 1
        );

        let mut q = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql));
        for value in binds {
            q = q.bind(value);
        }
        let values = q
            .fetch_all(&self.pool)
            .await
            .context("failed to fetch faceted distinct values")?;
        Ok(Arc::new(Self::option_values(values)))
    }

    /// Every field a faceted option list reads: its `source`, and those its scope
    /// narrows it by.
    fn facet_fields<'a>(
        source: &'a str,
        eq_scope: &'a [(String, String)],
        tag_scope: &'a [(String, Vec<String>)],
    ) -> impl Iterator<Item = &'a str> {
        let scoped = eq_scope.iter().map(|(key, _)| key.as_str());
        let tagged = tag_scope.iter().map(|(key, _)| key.as_str());
        std::iter::once(source).chain(scoped).chain(tagged)
    }

    /// The `AND …` conditions of a facet's scope, and the values bound to
    /// them (`$1`, `$2`, …), each written through the reader its field's kind
    /// calls for, so each is served by that field's index.
    ///
    /// An equality on a number field compares numbers when the value is one;
    /// a tag scope is containment of any of its tags, ORed. Keys must already
    /// have passed [`is_valid_field_name`].
    fn facet_scope_sql(
        &self,
        item_type: &str,
        eq_scope: &[(String, String)],
        tag_scope: &[(String, Vec<String>)],
    ) -> (String, Vec<String>) {
        let kinds = self.field_kinds(Some(item_type));
        let mut sql = String::new();
        let mut binds: Vec<String> = Vec::new();
        for (key, value) in eq_scope {
            let kind = kinds.get(key).copied().unwrap_or(FieldKind::Text);
            match kind {
                FieldKind::Number if value.trim().parse::<f64>().is_ok_and(f64::is_finite) => {
                    binds.push(value.trim().to_string());
                    sql.push_str(&format!(
                        " AND {} = ${}::numeric",
                        self.item_reader(item_type, key, FieldKind::Number),
                        binds.len()
                    ));
                }
                FieldKind::List => {
                    binds.push(value.clone());
                    let placeholder = format!("${}", binds.len());
                    sql.push_str(" AND ");
                    sql.push_str(&self.item_list_contains(item_type, key, &placeholder));
                }
                _ => {
                    binds.push(value.clone());
                    sql.push_str(&format!(
                        " AND {} = ${}",
                        self.item_reader(item_type, key, FieldKind::Text),
                        binds.len()
                    ));
                }
            }
        }
        for (key, ids) in tag_scope {
            let mut placeholders = Vec::new();
            for id in ids {
                binds.push(id.clone());
                placeholders.push(format!("${}", binds.len()));
            }
            let served = self.field_served(item_type, key, FieldKind::List);
            match super::field_sql::list_overlaps("item", key, served, &placeholders) {
                Some(any) => sql.push_str(&format!(" AND {any}")),
                None => sql.push_str(" AND FALSE"),
            }
        }
        // The site's own items only, in `host` mode.
        sql.push_str(&crate::tenant_scope::sql_filter("item.tenant_id"));
        (sql, binds)
    }

    /// Fetch UUIDs of tags appearing in `tag_field` of the items `access`
    /// admits that match the other active filters.
    ///
    /// Always the tags in use, with or without another active filter: a tag
    /// that only an item the viewer may not open holds is not among them. With
    /// no other filter active the answer is cached as
    /// [`Self::fetch_distinct_values`] caches a field's values. An empty
    /// `item_type` reads every type, as the results of such a gather do.
    pub async fn fetch_faceted_reachable_tag_ids(
        &self,
        tag_field: &str,
        item_type: &str,
        all_exposed: &[QueryFilter],
        exclude_field: &str,
        active: &HashMap<String, FilterValue>,
        access: &FacetAccess,
    ) -> Result<HashSet<Uuid>> {
        let parse = |tags: &[String]| {
            tags.iter()
                .filter_map(|s| Uuid::parse_str(s).ok())
                .collect()
        };

        self.load_content_type(Some(item_type).filter(|t| !t.is_empty()))
            .await;
        // A tag filter reads the field's key with or without the prefix
        // (`GatherQueryBuilder::build_category_filter`).
        let jsonb_key = tag_field.strip_prefix("fields.").unwrap_or(tag_field);
        if !is_valid_field_name(jsonb_key)
            || !(item_type.is_empty() || is_safe_identifier(item_type))
        {
            return Ok(HashSet::new());
        }
        let (eq_scope, tag_scope) = self
            .build_facet_scope(all_exposed, exclude_field, active)
            .await?;

        if access.asks_each() {
            let shown = self.values_shown(
                item_type, jsonb_key, true, &eq_scope, &tag_scope, access, None,
            );
            return Ok(parse(&shown.await?));
        }

        let cache_key = (eq_scope.is_empty() && tag_scope.is_empty())
            .then(|| Self::options_cache_key("tags", item_type, jsonb_key, access))
            .flatten();
        if let Some(cached) = self.cached_options(cache_key.as_ref()) {
            return Ok(parse(&cached.values));
        }

        let (scope, binds) = self.facet_scope_sql(item_type, &eq_scope, &tag_scope);
        let read = Self::facet_fields(jsonb_key, &eq_scope, &tag_scope);
        let rows = access.option_rows(read);
        let of_type = if item_type.is_empty() {
            "TRUE".to_string()
        } else {
            format!("type = '{item_type}'")
        };
        // key validated by is_valid_field_name above
        let list = self.item_reader(item_type, jsonb_key, FieldKind::List);
        let sql = Self::tags_sql(&list, &of_type, &format!("{rows}{scope}"));

        let mut q = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql));
        for value in binds {
            q = q.bind(value);
        }

        let tag_strings: Vec<String> = q
            .fetch_all(&self.pool)
            .await
            .context("failed to fetch reachable tag IDs")?;
        let tag_ids = parse(&tag_strings);
        if let Some(key) = cache_key {
            self.distinct_values_cache.insert(
                key,
                Arc::new(OptionValues {
                    values: tag_strings,
                    more: false,
                }),
            );
        }
        Ok(tag_ids)
    }

    /// Load every gather from the database: the catalogue's and each site's.
    ///
    /// # Errors
    ///
    /// When the rows cannot be read, or one does not parse: it is the only one
    /// left out.
    pub async fn load_queries(&self) -> Result<()> {
        let _reload = self.writes.lock().await;
        // Of one moment: a copy a site makes between two reads would be read
        // with the catalogue's gather missing, or the other way round.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .await
            .context("failed to load queries")?;
        let catalogue = store::catalogue(&mut *tx).await?;
        let sites = store::of_sites(&mut *tx, None).await?;
        tx.commit().await.context("failed to load queries")?;

        let mut failed = Ok(());
        let catalogue = parsed(catalogue.into_iter().map(store::Row::parse), &mut failed);
        let sites = parsed(sites.into_iter().map(store::OwnRow::parse), &mut failed);
        self.registry.write().replace(catalogue, sites);
        self.changed();
        failed
    }

    /// Read `site`'s own gathers again and no other's: what a change of them on
    /// another server does here.
    ///
    /// # Errors
    ///
    /// As [`Self::load_queries`].
    pub async fn reload_site(&self, site: Uuid) -> Result<()> {
        self.distinct_values_cache.invalidate_all();
        {
            let _reload = self.writes.lock().await;
            let rows = store::of_sites(&self.pool, Some(site)).await?;
            let mut failed = Ok(());
            let own = parsed(rows.into_iter().map(store::OwnRow::parse), &mut failed);
            self.registry
                .write()
                .replace_site(site, own.into_iter().map(|(_, own)| own));
            self.changed();
            failed?;
        }
        self.sync_canonical_redirects(Some(site)).await;
        Ok(())
    }

    /// Reload all queries from the database into cache.
    ///
    /// Called periodically by the background reload task to keep the
    /// cache fresh so that external database changes become visible.
    /// Delegates to [`load_queries`](Self::load_queries), then ensures
    /// redirects exist for queries with a `canonical_url`.
    pub async fn reload_from_db(&self) -> Result<()> {
        self.load_queries().await?;
        self.sync_canonical_redirects(None).await;
        Ok(())
    }

    /// How often the background task in `AppState::new` calls
    /// [`Self::reload_from_db`]: [`GatherConfig::ttl`].
    pub fn reload_interval(&self) -> Duration {
        self.reload_interval
    }

    /// Read this server's queries again and drop its distinct values: what
    /// another server's `Gather` bump does here.
    pub async fn refresh_local(&self) -> Result<()> {
        self.distinct_values_cache.invalidate_all();
        self.refusals_cache.invalidate_all();
        self.reload_from_db().await
    }

    /// Ensure 301 redirects exist from `/gather/{query_id}` to `canonical_url`
    /// for every query that has one set.
    ///
    /// Idempotent: a redirect that is there, an edited one too, stays. Silently
    /// skips if the `redirect` table does not exist (plugin not installed).
    ///
    /// Of the sites' own gathers, or `site`'s alone; the catalogue's go to the
    /// main site, which alone ever had them. A gather a site was given at the
    /// upgrade and has not saved gets none ([`Own::given`]).
    async fn sync_canonical_redirects(&self, site: Option<Uuid>) {
        let wanted: Vec<(Uuid, GatherQuery)> = {
            let registry = self.registry.read();
            let main = crate::models::tenant::DEFAULT_TENANT_ID;
            let catalogue = registry
                .of(main)
                .filter(|query| registry.own(main, &query.query_id).is_none())
                .map(|query| (main, query));
            let own = registry
                .owned()
                .filter(|(_, own)| !own.given)
                .map(|(site, own)| (site, &own.query));
            catalogue
                .chain(own)
                .filter(|(of, query)| {
                    site.is_none_or(|site| site == *of) && query.display.canonical_url.is_some()
                })
                .map(|(of, query)| (of, query.clone()))
                .collect()
        };
        let mut added = false;
        for (site, query) in wanted {
            added |= self.sync_canonical_redirect(site, &query).await;
        }
        if added {
            bump(CacheKind::Redirects);
        }
    }

    /// The redirect for one query's `canonical_url`, as above. True if a row
    /// was added, so the caller can tell the servers' redirect caches. None is
    /// added for a site that is gone: the lock waits for one being removed.
    async fn sync_canonical_redirect(&self, site: Uuid, query: &GatherQuery) -> bool {
        let Some(ref canonical) = query.display.canonical_url else {
            return false;
        };
        let source = format!("/gather/{}", query.query_id);
        let result = sqlx::query(
            "INSERT INTO redirect (id, source, destination, status_code, language, created, tenant_id) \
                 SELECT gen_random_uuid(), $1, $2, 301, 'en', EXTRACT(EPOCH FROM NOW())::bigint, t.id \
                 FROM tenant t WHERE t.id = $3 AND NOT EXISTS ( \
                     SELECT 1 FROM redirect WHERE source = $1 AND language = 'en' AND tenant_id = $3 \
                 ) FOR KEY SHARE OF t",
        )
        .bind(&source)
        .bind(canonical)
        .bind(site)
        .execute(&self.pool)
        .await;

        match result {
            Ok(done) => done.rows_affected() > 0,
            Err(e) => {
                let msg = e.to_string();
                // Ignore "relation does not exist" — redirects plugin not installed
                if !msg.contains("redirect") || !msg.contains("does not exist") {
                    tracing::warn!(
                        query_id = %query.query_id,
                        error = %e,
                        "failed to sync canonical redirect"
                    );
                }
                false
            }
        }
    }

    /// Execute a registered query by ID.
    pub async fn execute(
        &self,
        query_id: &str,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_id: Uuid,
        context: &QueryContext,
    ) -> Result<GatherResult> {
        self.execute_with_stages(query_id, page, exposed_filters, &[stage_id], context)
            .await
    }

    /// Execute a registered query with stage overlay.
    ///
    /// Items in any of the provided stages will be included in results.
    pub async fn execute_with_stages(
        &self,
        query_id: &str,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_ids: &[Uuid],
        context: &QueryContext,
    ) -> Result<GatherResult> {
        let query = self
            .get_query(query_id)
            .ok_or_else(|| anyhow::anyhow!("query not found: {query_id}"))?;

        self.execute_definition_with_stages(
            &query.definition,
            &query.display,
            page,
            exposed_filters,
            stage_ids,
            context,
        )
        .await
    }

    /// Execute a query definition directly (for ad-hoc queries).
    pub async fn execute_definition(
        &self,
        definition: &QueryDefinition,
        display: &QueryDisplay,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_id: Uuid,
        context: &QueryContext,
    ) -> Result<GatherResult> {
        self.execute_definition_with_stages(
            definition,
            display,
            page,
            exposed_filters,
            &[stage_id],
            context,
        )
        .await
    }

    /// Execute a query definition with stage overlay.
    pub async fn execute_definition_with_stages(
        &self,
        definition: &QueryDefinition,
        display: &QueryDisplay,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_ids: &[Uuid],
        context: &QueryContext,
    ) -> Result<GatherResult> {
        self.run_definition(
            definition,
            display,
            page,
            exposed_filters,
            stage_ids,
            context,
            &RunScope::SITE,
        )
        .await
    }

    /// [`Self::execute_definition_with_stages`] without the first `skip` rows
    /// the viewer may see, which another listing shows: page 1 begins after
    /// them and the total leaves them out. They are counted, not fetched, so
    /// a large `skip` costs a page no more rows than a small one.
    #[allow(clippy::too_many_arguments)] // The call above and the rows to skip.
    pub async fn execute_definition_after(
        &self,
        definition: &QueryDefinition,
        display: &QueryDisplay,
        page: u32,
        skip: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_ids: &[Uuid],
        context: &QueryContext,
    ) -> Result<GatherResult> {
        self.run_definition(
            definition,
            display,
            page,
            exposed_filters,
            stage_ids,
            context,
            &RunScope {
                skip,
                ..RunScope::SITE
            },
        )
        .await
    }

    /// Run a definition a plugin submitted through the `query` host interface
    /// (`docs/design/plugin-query-surface.md`).
    ///
    /// The host has already applied the plugin rules (its table allowlist, the
    /// bounds, what may join what) and chosen the viewer, stages and language
    /// in `context` and `stage_ids`; this runs the definition through the same
    /// pipeline every gather uses, under the plugin statement timeout. `scope`
    /// says whether the base is one of the plugin's own tables, which carries no
    /// viewer semantics, and which of its tables a relationship may join.
    pub async fn execute_for_plugin(
        &self,
        definition: &QueryDefinition,
        page: u32,
        per_page: u32,
        stage_ids: &[Uuid],
        context: &QueryContext,
        scope: &PluginScope,
    ) -> Result<GatherResult> {
        let display = QueryDisplay {
            items_per_page: Some(per_page),
            ..QueryDisplay::default()
        };
        let run = RunScope {
            timeout: PLUGIN_STATEMENT_TIMEOUT,
            own_base: scope.own_base,
            own_tables: &scope.own_tables,
            by_cursor: false,
            skip: 0,
            depth: 0,
        };
        self.run_definition(
            definition,
            &display,
            page,
            HashMap::new(),
            stage_ids,
            context,
            &run,
        )
        .await
    }

    /// The one execution path, for a site's gathers and a plugin's.
    async fn run_definition(
        &self,
        definition: &QueryDefinition,
        display: &QueryDisplay,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_ids: &[Uuid],
        context: &QueryContext,
        scope: &RunScope<'_>,
    ) -> Result<GatherResult> {
        crate::shallow::shallow(self.run_definition_boxed(
            definition,
            display,
            page,
            exposed_filters,
            stage_ids,
            context,
            scope,
        ))
        .await
    }

    /// `run_definition`'s body, boxed by it (`crate::shallow`).
    async fn run_definition_boxed(
        &self,
        definition: &QueryDefinition,
        display: &QueryDisplay,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_ids: &[Uuid],
        context: &QueryContext,
        scope: &RunScope<'_>,
    ) -> Result<GatherResult> {
        // The telemetry gather choke point: every `execute*` lands here.
        crate::telemetry::profile::count_gather();
        crate::edge_cache::tags::record_items();
        let lists = access::ListedKinds::of(definition);
        if lists.profiles || lists.translations {
            crate::edge_cache::tags::record_profiles();
        }
        let span = tracing::trace_span!(
            target: crate::telemetry::TARGET,
            "gather.execute",
            trovato.gather.base_table = %definition.base_table,
            trovato.gather.item_type = definition.item_type.as_deref().unwrap_or(""),
        );
        tracing::Instrument::instrument(
            super::boxed(|| {
                self.run_definition_inner(
                    definition,
                    display,
                    page,
                    exposed_filters,
                    stage_ids,
                    context,
                    scope,
                )
            }),
            span,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_definition_inner(
        &self,
        definition: &QueryDefinition,
        display: &QueryDisplay,
        page: u32,
        exposed_filters: HashMap<String, FilterValue>,
        stage_ids: &[Uuid],
        context: &QueryContext,
        scope: &RunScope<'_>,
    ) -> Result<GatherResult> {
        // A network wide definition, and any over a network only table,
        // answers nothing on a site host, whatever asked it (a registered
        // gather is already hidden by `served_here`; this covers a definition
        // run directly, one a plugin builds in code, say).
        if crate::tenant_scope::on_site_host()
            && (definition.network_wide
                || crate::tenant_scope::is_network_only_table(&definition.base_table))
        {
            anyhow::bail!("query not found");
        }
        // Performance guardrails: validate definition before execution
        let validation_errors = Self::validate_definition_with(definition, scope.own_tables);
        if !validation_errors.is_empty() {
            anyhow::bail!("Query validation failed: {}", validation_errors.join("; "));
        }
        let viewer = context
            .viewer
            .clone()
            .unwrap_or_else(UserContext::anonymous);
        let entity = if scope.own_base {
            None
        } else {
            self.check_base_table(definition, &viewer)?
        };
        // An entity table's rows (B331) are read like a plugin's own table: no
        // item access pass, no row URL or author, the permission
        // `check_base_table` checks being the whole grant.
        let plain_rows = scope.own_base || entity.is_some();

        // The gather's own page size, or the site's when it names none
        // (B160), capped to the configured maximum (GATHER_MAX_PAGE_SIZE), or
        // to the site's cap where a visitor chooses the size.
        let max_page = context.page_size_cap.unwrap_or(self.max_page_size);
        let requested = match display.items_per_page {
            Some(own) => own,
            None => self.site_items_per_page().await,
        };
        if requested > max_page {
            tracing::warn!(
                requested = requested,
                capped = max_page,
                "items_per_page exceeds maximum, capping"
            );
        }

        // A filter naming a ranked candidate provider nobody registered can
        // match nothing. Say so before any work: an administrator gets the
        // error naming the plugin to enable, anyone else no rows and no total
        // (an aggregate gather would otherwise still return its one row).
        let provider_errors = Self::ranked_provider_errors(definition);
        if !provider_errors.is_empty() {
            if viewer.can("administer site") {
                anyhow::bail!("{}", provider_errors.join("; "));
            }
            tracing::error!(
                errors = %provider_errors.join("; "),
                "gather names an unregistered ranked provider"
            );
            return Ok(GatherResult::empty(page, requested.min(max_page)));
        }

        // Apply exposed filters
        let mut resolved_definition = self
            .resolve_exposed_filters(definition.clone(), exposed_filters)
            .await?;
        // While a plugin that guards fields is missing, a hidden field steers
        // nothing either (B663).
        let fields_closed =
            !scope.own_base && self.fields_closed(&resolved_definition, &viewer).await?;
        if fields_closed {
            // An include's own includes stay, and find nothing by a field its rows
            // are without: the rows have a key for each.
            let nested = (scope.depth > 0).then(|| resolved_definition.includes.clone());
            if self.drop_field_steering(&mut resolved_definition, context) {
                return Ok(GatherResult::empty(page, requested.min(max_page)));
            }
            if let Some(nested) = nested {
                resolved_definition.includes = nested;
            }
        }
        // A table with no stages is read whole, as a plugin's own table is
        // (`host::query`): its definition need not say `"stage_aware": false`.
        if entity.is_some_and(|entity| !entity.staged) {
            resolved_definition.stage_aware = false;
        }

        // Resolve contextual values (CurrentUser, CurrentTime, UrlArg,
        // CurrentItem/CurrentItemField).
        let (resolved_definition, missing_current_item) =
            Self::resolve_contextual_values(resolved_definition, context);

        // A filter named the item the page shows, and there is none (B186): the
        // gather must render nothing, not an unfiltered list. Short-circuit
        // before the query builder ever sees the (now-Null) filter, the same
        // way a missing current item makes a tile that asks for it invisible.
        if missing_current_item {
            let per_page = requested.min(max_page);
            return Ok(GatherResult::empty(page, per_page));
        }

        // Resolve `url` filters to the items they name, for the stages and
        // language this read is made in. A plugin's own table has no URLs.
        let mut resolved_definition = if plain_rows {
            resolved_definition
        } else {
            self.resolve_url_filters(resolved_definition, stage_ids, context)
                .await?
        };

        // Resolve a lightweight-record gather (P11g / D-54): rewrite the
        // definition to target the record's table with translated field
        // references, and capture the record context (name + published column +
        // field targets) the builder and field-access pass need. `None` for every
        // Item gather, leaving its definition — and emitted SQL — untouched.
        let record_ctx = self.resolve_record_context(&mut resolved_definition)?;
        let term_category = match &record_ctx {
            Some(rc) => Self::check_term_category_filter(&resolved_definition, rc)?,
            None => None,
        };
        // A viewer who may not see a field must not steer a listing by it: an
        // exposed filter or a sort on that field would show its values in
        // which rows match and in what order (B531).
        if record_ctx.is_none()
            && !plain_rows
            && let (Some(items), Some(item_type)) = (
                self.item_access.get(),
                // A listing of profiles alone need not name their one type. What
                // may list others beside them is held by the builder, row by row
                // (`GatherQueryBuilder::add_profile_field_rule`).
                resolved_definition.item_type.clone().or_else(|| {
                    let kinds = &resolved_definition.kinds;
                    (!kinds.is_empty()
                        && kinds
                            .iter()
                            .all(|k| k == crate::content::kind::PROFILE_KIND))
                    .then(|| crate::content::kind::PROFILE_TYPE.to_string())
                }),
            )
        {
            let named = |field: &str| {
                let path = field.strip_prefix("fields.")?;
                Some(access::governing_field(path).to_string())
            };
            // A tag or a plugin's operator reads the field of the name, with
            // `fields.` before it or not. (A search or a ranked filter reads
            // none by its name.)
            let filtered = |filter: &QueryFilter| match filter.operator {
                FilterOperator::HasTag
                | FilterOperator::HasAnyTag
                | FilterOperator::HasAllTags
                | FilterOperator::HasTagOrDescendants
                | FilterOperator::Custom(_) => {
                    let path = filter.field.strip_prefix("fields.");
                    let path = path.unwrap_or(&filter.field);
                    Some(access::governing_field(path).to_string())
                }
                _ => named(&filter.field),
            };
            let asked: Vec<String> = resolved_definition
                .filters
                .iter()
                .filter(|f| f.exposed)
                .filter_map(filtered)
                .chain(
                    resolved_definition
                        .sorts
                        .iter()
                        .filter_map(|s| named(&s.field)),
                )
                .collect();
            if !asked.is_empty() {
                let decisions = items
                    .field_access_decisions(&viewer, &item_type, &asked, "view")
                    .await;
                let denied =
                    |name: Option<String>| name.is_some_and(|n| decisions.get(&n) == Some(&false));
                resolved_definition
                    .filters
                    .retain(|f| !(f.exposed && denied(filtered(f))));
                resolved_definition
                    .sorts
                    .retain(|s| !denied(named(&s.field)));
            }
        }
        // As above for a listing of comments, by every name an operator or an
        // order reads a field by. One that names no type may hold comments of a
        // type that keeps the field from the viewer beside others that do not:
        // the builder leaves those out once a filter chooses by it
        // (`GatherQueryBuilder::add_comment_field_rule`), so only the order,
        // which is the gather's and not the visitor's, is dropped here.
        if record_ctx.is_none() && !plain_rows && lists_comments(&resolved_definition) {
            let hidden: Vec<String> = self
                .hidden_comment_fields(&viewer, crosses_sites(&resolved_definition))
                .await?
                .into_iter()
                .filter(|(name, _)| {
                    let only = resolved_definition.item_type.as_ref();
                    only.is_none_or(|only| only == name)
                })
                .flat_map(|(_, fields)| fields)
                .collect();
            if resolved_definition.item_type.is_some() {
                resolved_definition.filters.retain(|f| {
                    !(f.exposed
                        && f.table_alias.is_none()
                        && access::Reads::of_filter(f).any_of(&hidden))
                });
            }
            resolved_definition.sorts.retain(|s| {
                s.table_alias.is_some() || !access::Reads::of(&s.field).any_of(&hidden)
            });
        }
        // An owned vocabulary's terms are not for a viewer who may not read it
        // (B189): no rows and no total, the same answer as a missing one.
        if let Some(category) = &term_category
            && !self.term_category_readable(category, &viewer).await?
        {
            return Ok(GatherResult::empty(page, requested.min(max_page)));
        }
        // The columns an explicit field list asked for (physical names); empty
        // for a whole-row read. A term's URL needs its id, so a list without
        // one gets it.
        let term_projection: Vec<String> = if term_category.is_some() {
            if !resolved_definition.fields.is_empty()
                && !resolved_definition
                    .fields
                    .iter()
                    .any(|f| f.table_alias.is_none() && f.field_name == "id")
            {
                resolved_definition.fields.push(super::types::QueryField {
                    field_name: "id".to_string(),
                    table_alias: None,
                    label: None,
                });
            }
            resolved_definition
                .fields
                .iter()
                .filter(|f| f.table_alias.is_none())
                .map(|f| f.field_name.clone())
                .collect()
        } else {
            Vec::new()
        };

        // Resolve category hierarchy for HasTagOrDescendants filters
        let resolved_definition = self
            .resolve_category_hierarchies(resolved_definition)
            .await?;

        // Resolve custom filter extensions (expand hierarchies, etc.)
        let final_definition = self.resolve_custom_filters(resolved_definition).await?;

        // Resolve semantic-similarity filters: embed the query text, run a
        // pgvector search, and rewrite to an `id IN (...)` candidate set. Runs
        // last so the rewritten predicate composes with every other resolved
        // filter, sort, and the pager.
        let final_definition = self
            .resolve_ranked_filters(final_definition, &viewer)
            .await?;

        // Split includes from definition to avoid cloning the full tree
        // just for the query builder (which only uses filters/sorts/fields).
        let includes = final_definition.includes.clone();
        // Field-projection metadata for the field-access pass (Story 3.4),
        // captured before `final_definition` is moved into the builder def.
        let is_star = final_definition.fields.is_empty();
        let field_map = access::field_projection_map(&final_definition.fields);
        // A projection of the whole `fields` column is filtered like `item.*`.
        let whole_fields_keys = access::whole_fields_projection_keys(&final_definition.fields);
        // The keys the projection actually produces. A plain column is projected
        // unaliased, so its key is its field name and NOT its label; taking the
        // label here meant the row-rebuild below retained a key no row had, and
        // dropped the column's real one. Any gather that labelled a plain column
        // silently lost that column's values. `QueryField::result_key` is the
        // one place that rule lives.
        let output_keys: Vec<String> = final_definition
            .fields
            .iter()
            .map(|f| f.result_key().to_string())
            .collect();
        let builder_def = QueryDefinition {
            includes: HashMap::new(),
            ..final_definition
        };

        // Build and execute queries (per_page clamped to the maximum above)
        let per_page = requested.min(max_page);
        let (builder, tag_fields) = super::boxed(|| {
            self.query_builder(
                builder_def,
                record_ctx.as_ref(),
                plain_rows,
                &viewer,
                stage_ids,
                context,
                fields_closed,
            )
        })
        .await?;
        // A tag page reads `item_tag_index` by cursor (BG11 part 7): no
        // count, no page number. Only from its first page or a cursor: a
        // numbered page past the first (an old link), and a page offset past
        // rows another spread shows, are read the counted way.
        let from_cursor = page <= 1
            || context
                .page_at
                .as_deref()
                .is_some_and(|t| super::tag_cursor::Cursor::from_token(t).is_some());
        let tag_page = if record_ctx.is_none()
            && !plain_rows
            && scope.by_cursor
            && display.layout.offset == 0
            && from_cursor
        {
            super::tag_cursor::plan(builder.definition(), stage_ids, |name| {
                tag_fields.contains(name)
            })
        } else {
            None
        };

        let access_checked = if record_ctx.is_none() && !plain_rows {
            self.item_access.get()
        } else {
            None
        };
        // Execute count and main queries with a statement timeout for safety.
        // Use a transaction so SET LOCAL applies correctly and resets on commit/rollback.
        //
        // An access checked page is placed by a counting scan and then read by
        // windows over the same candidate positions (B399), so both read one
        // snapshot: under READ COMMITTED a row committed between them shifts
        // every later position, and a window would miss the page's last rows.
        // A counted page and its total read one snapshot for the same reason.
        let mut tx = if access_checked.is_some() {
            self.pool
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
                .await
        } else {
            self.pool.begin().await
        }
        .context("failed to begin transaction")?;

        // Set the statement timeout within this transaction: 10 seconds for a
        // site's gather, the raw path's 5 for a plugin's.
        sqlx::query(AssertSqlSafe(format!(
            "SET LOCAL statement_timeout = '{}'",
            scope.timeout
        )))
        .execute(&mut *tx)
        .await
        .context("failed to set statement timeout")?;

        let page_path = match access_checked {
            Some(items) if tag_page.is_none() => {
                let stage_aware = builder.definition().stage_aware;
                let lists = access::ListedKinds::of(builder.definition());
                let published_only = builder.scan_reads_published_only();
                Self::page_path(
                    &mut tx,
                    items,
                    &viewer,
                    published_only,
                    stage_aware,
                    lists,
                    stage_ids,
                )
                .await?
            }
            _ => access::PagePath::Scan,
        };
        let (builder, by_sql) = match page_path {
            access::PagePath::Sql(rule) => (builder.with_site_rule(rule), true),
            access::PagePath::Scan => (builder, false),
        };
        // A gather set to no rows a page shows one, as the scan pages it.
        let per_page = if by_sql { per_page.max(1) } else { per_page };
        let skip = u64::from(scope.skip);
        // The page's first row, counted from the listing's first.
        let start = skip + u64::from(page.saturating_sub(1)) * u64::from(per_page);

        // The access scan counts what this viewer can see (`fetch_access_filtered`
        // returns the count with the page). Everywhere else the SQL count is
        // that already: an item gather whose predicate is the whole access rule
        // (B507), a record gather's published filter, an unwired harness, which
        // enforces nothing, and a plugin's own table, which has no viewer
        // semantics.
        let sql_total = if by_sql || (access_checked.is_none() && tag_page.is_none()) {
            let count_sql = builder.build_count();
            let total: i64 = sqlx::query_scalar(AssertSqlSafe(count_sql))
                .fetch_one(&mut *tx)
                .await
                .context("failed to execute count query")?;
            Some(total.max(0) as u64)
        } else {
            None
        };

        // Item-access + over-fetch/backfill (Story 3.4, §4 / D-26) then
        // field-level filtering across the page.
        let mut cursor_links = None;
        let (page_rows, access_capped, visible_total, access_paging) = if plain_rows {
            // A plugin's own table: no access pass, no field tier. The allowlist
            // that let the plugin name it is the whole grant.
            (
                Self::fetch_window(&builder, start, per_page, &mut tx).await?,
                false,
                None,
                None,
            )
        } else if let Some(rc) = &record_ctx {
            // Lightweight-record page (P11g / D-54, D-55): the record-level
            // (published) filter is already an exact SQL predicate, so there is no
            // per-item over-fetch loop — fetch the page and refine fields through
            // the same FR-8 seam Items use.
            let (rows, capped) = self
                .fetch_record_page(&builder, &viewer, start, per_page, &mut tx, rc)
                .await?;
            (access::ItemRows::not_items(rows), capped, None, None)
        } else if let Some(tag) = tag_page {
            // Boxed for the same reason as the access pass below.
            let (rows, capped, links) = super::boxed(|| {
                self.fetch_tag_cursor(
                    &builder,
                    &viewer,
                    tag,
                    per_page,
                    &mut tx,
                    is_star,
                    &field_map,
                    &whole_fields_keys,
                    &output_keys,
                    context.page_at.as_deref(),
                )
            })
            .await?;
            cursor_links = Some(links);
            (rows, capped, None, None)
        } else if let Some(items) = access_checked.filter(|_| by_sql) {
            // Past the end there is nothing to read, and finding that out by
            // offset would read the whole listing.
            let mut rows = if start < sql_total.unwrap_or(0) {
                Self::fetch_window(&builder, start, per_page, &mut tx).await?
            } else {
                access::ItemRows::default()
            };
            super::boxed(|| {
                self.apply_field_filtering(
                    &mut tx,
                    items,
                    &viewer,
                    &builder,
                    &mut rows,
                    is_star,
                    &field_map,
                    &whole_fields_keys,
                    &output_keys,
                )
            })
            .await;
            (rows, false, None, None)
        } else {
            // Boxed: the access pass holds the planner, its windows and the
            // checks' futures, and inline it pushes a debug build's test
            // threads, which nest a whole request in one future, past their
            // stack.
            super::boxed(|| {
                self.fetch_access_filtered(
                    &builder,
                    &viewer,
                    page,
                    per_page,
                    skip,
                    &mut tx,
                    is_star,
                    &field_map,
                    &whole_fields_keys,
                    &output_keys,
                    context.page_at.as_deref(),
                )
            })
            .await?
        };

        let access::ItemRows {
            mut rows,
            items: row_items,
        } = page_rows;

        // Commit transaction (SET LOCAL resets automatically)
        tx.commit()
            .await
            .context("failed to commit query transaction")?;

        // Execute includes (batched sub-queries). Child gathers inherit the
        // viewer via the cloned context, so they are access-filtered too. Those of
        // an include wait until its rows are as they are given (below).
        if !includes.is_empty() && scope.depth == 0 {
            let rows = (rows.as_mut_slice(), row_items.as_slice(), &builder);
            self.execute_includes(rows, &includes, stage_ids, context, 0)
                .await?;
        }

        // Give every row the address it is actually read at. Items get
        // `/item/{id}`; a `category_term` gather (B185) gets its term's page
        // URL; any other record type has no address convention of its own.
        if !plain_rows {
            match &record_ctx {
                None => {
                    self.resolve_row_urls(&mut rows, &row_items, stage_ids, context)
                        .await;
                    self.resolve_row_authors(&mut rows, &row_items, &viewer)
                        .await;
                    self.resolve_row_files(
                        &mut rows,
                        &row_items,
                        &viewer,
                        stage_ids,
                        context.language.as_deref(),
                    )
                    .await;
                    self.drop_hidden_links(&mut rows, &row_items, &field_map, &viewer)
                        .await;
                }
                Some(rc) if rc.name == CATEGORY_TERM_RECORD_TYPE => {
                    self.resolve_term_row_urls(&mut rows, &term_projection, stage_ids, context)
                        .await;
                }
                Some(_) => {}
            }
        }

        if !includes.is_empty() && scope.depth > 0 {
            let rows = (rows.as_mut_slice(), row_items.as_slice(), &builder);
            self.execute_includes(rows, &includes, stage_ids, context, scope.depth)
                .await?;
        }

        let item_ids: Vec<Uuid> = row_items.iter().map(|item| item.id).collect();
        if let Some(links) = cursor_links {
            return Ok(GatherResult::by_cursor(rows, per_page, links)
                .with_access_capped(access_capped)
                .with_item_ids(item_ids));
        }
        let total = visible_total
            .or(sql_total)
            .unwrap_or(0)
            .saturating_sub(skip);
        let mut result = GatherResult::new(rows, total, page, per_page)
            .with_access_capped(access_capped)
            .with_item_ids(item_ids);
        if let Some(paging) = access_paging {
            result = result.with_access_paging(
                paging.total_is_lower_bound,
                paging.next,
                paging.retry_at,
                paging.page_at,
            );
        }
        Ok(result)
    }

    /// Give each row a `url`: its URL alias when it has one, `/item/{id}`
    /// otherwise.
    ///
    /// **One query for the whole result set**, not one per row and not one per
    /// render. Every shipped listing template emitted `/item/{{ row.id }}`
    /// because the row had nothing else to emit, so a site built on the kernel
    /// advertised UUIDs in every link on every listing while the friendly URL the
    /// item itself was served at sat in `url_alias` unused. A template cannot fix
    /// that on its own: resolving an alias is a database lookup, and a template
    /// doing one per row is the shape this exists to avoid.
    ///
    /// The address is that of the row's own item (`row_items`, one per row),
    /// whatever the gather shows as `id`. A row without an `id` — an
    /// explicit-field gather that did not select one — gets no `url`, and its
    /// template falls back to whatever it did before.
    ///
    /// A failed lookup is not fatal: `/item/{id}` links are worth more than a
    /// failed page, and are exactly what the listing rendered before.
    async fn resolve_row_urls(
        &self,
        rows: &mut [serde_json::Value],
        row_items: &[access::RowItem],
        stage_ids: &[Uuid],
        context: &QueryContext,
    ) {
        let ids: Vec<String> = rows
            .iter()
            .zip(row_items)
            .filter(|(row, _)| row_id(row).is_some())
            .map(|(_, item)| item.id.to_string())
            .collect();
        if ids.is_empty() {
            return;
        }

        let language = context.language.as_deref().unwrap_or("en");
        let urls = UrlAlias::canonical_urls_for_ids(&self.pool, &ids, stage_ids, language).await;

        for (row, item) in rows.iter_mut().zip(row_items) {
            if row_id(row).is_none() {
                continue;
            }
            let Some(url) = urls.get(&item.id.to_string()) else {
                continue;
            };
            if let Some(object) = row.as_object_mut() {
                object.insert("url".to_string(), serde_json::Value::String(url.clone()));
            }
        }
    }

    /// Give each row that carries an `author_id` an `author`: its own item's
    /// (`row_items`, one per row), whatever the gather shows as `author_id`,
    /// as the display name, and a profile link only when `viewer` may see one
    /// (B166).
    ///
    /// **One query for the whole result set**, through the same `UserService`
    /// lookup the item page and `/api/item` resolve an author through — never
    /// one per row. A `SELECT item.*` row always carries `author_id` (every
    /// base-table column survives field filtering); an explicit-field gather
    /// needs it in its own output fields, exactly as `url` needs `id` — a row
    /// without one gets no `author` rather than a wrong one.
    ///
    /// A row that already has an `author` key keeps it: a gather may define
    /// an include by that name, and its result is not this byline's to
    /// replace. Such a gather's templates read the include instead.
    async fn resolve_row_authors(
        &self,
        rows: &mut [serde_json::Value],
        row_items: &[access::RowItem],
        viewer: &UserContext,
    ) {
        if rows.is_empty() {
            return;
        }
        let Some(users) = self.users.get() else {
            return;
        };

        let ids: Vec<Uuid> = rows
            .iter()
            .zip(row_items)
            .filter(|(row, _)| shows_author(row))
            .map(|(_, item)| item.author_id)
            .collect();
        if ids.is_empty() {
            return;
        }

        let views = users.author_views(&ids, viewer).await;
        for (row, item) in rows.iter_mut().zip(row_items) {
            if !shows_author(row) {
                continue;
            }
            let Some(view) = views.get(&item.author_id) else {
                continue;
            };
            // A gather's own `author` (an include of that name, which has
            // already run) is what its author asked for: never replace it.
            if let Some(object) = row.as_object_mut()
                && !object.contains_key("author")
            {
                object.insert(
                    "author".to_string(),
                    serde_json::to_value(view).unwrap_or(serde_json::Value::Null),
                );
            }
        }
    }

    /// Give each row its File fields' files under `files.<field>`, each
    /// `{id, url, filename, mime, size, alt}`: what the item page gives a template as
    /// `referenced_files`, so a teaser list prints an image and its alt text.
    ///
    /// **One query for the whole result set**, for every file every row names.
    /// A row's File fields are those of its own item's type (`row_items`, one
    /// per row), read from `fields.<name>`, or from `<name>` when the
    /// gather projected the field on its own; a row without an `id` gets
    /// nothing. A file is given to a row only when that row's own item
    /// references it, whatever the row shows as `id`, or to an administrator.
    /// The row already passed item access, so this is a stricter form of the
    /// rule `/files/{path}` serves a file by (any viewable referencing item, or
    /// the uploader of an orphan), never a way round it. A row with no such file gets no `files` key, and a gather's
    /// own `files` (a column or an include of that name) is never replaced.
    ///
    /// In a `language`, their texts are those of their translations.
    ///
    /// A failed lookup is not fatal: the row keeps its bare file ids, which is
    /// what it carried before.
    async fn resolve_row_files(
        &self,
        rows: &mut [serde_json::Value],
        row_items: &[access::RowItem],
        viewer: &UserContext,
        stage_ids: &[Uuid],
        language: Option<&str>,
    ) {
        let (Some(items), Some(files), Some(types)) = (
            self.item_access.get(),
            self.files.get(),
            self.content_types.get(),
        ) else {
            return;
        };

        // Each row's item, and what each of its File and Media fields names:
        // files, or media items.
        let mut file_fields: HashMap<String, Vec<(String, bool)>> = HashMap::new();
        let mut wanted: Vec<(usize, Uuid, NamedFiles)> = Vec::new();
        for (index, (row, item)) in rows.iter().zip(row_items).enumerate() {
            if row_id(row).is_none() {
                continue;
            }
            let row_type = item.item_type.as_str();
            if !file_fields.contains_key(row_type) {
                let names = types
                    .get_or_load(row_type)
                    .await
                    .ok()
                    .flatten()
                    .map(|def| {
                        def.fields
                            .iter()
                            .filter_map(|f| {
                                let media = crate::content::media_field::is_media_field(f);
                                (media || crate::content::file_refs::is_file_field(f))
                                    .then(|| (f.field_name.clone(), media))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                file_fields.insert(row_type.to_string(), names);
            }
            let named: NamedFiles = file_fields[row_type]
                .iter()
                .filter_map(|(name, media)| {
                    let value = row
                        .get("fields")
                        .and_then(|fields| fields.get(name))
                        .or_else(|| row.get(name));
                    let ids = crate::content::file_refs::file_field_ids(value);
                    (!ids.is_empty()).then(|| (name.clone(), *media, ids))
                })
                .collect();
            if !named.is_empty() {
                wanted.push((index, item.id, named));
            }
        }
        if wanted.is_empty() {
            return;
        }

        let ids_of = |of_media: bool| {
            let mut ids: Vec<Uuid> = wanted
                .iter()
                .flat_map(|(_, _, named)| named)
                .filter(|(_, media, _)| *media == of_media)
                .flat_map(|(_, _, ids)| ids.iter().copied())
                .collect();
            ids.sort();
            ids.dedup();
            ids
        };
        let ids = ids_of(false);
        let shown: Vec<Uuid> = wanted.iter().map(|(_, id, _)| *id).collect();
        let storage = files.storage();
        // Every row's media in one statement, under the rule their files are
        // served by (`content::media_load`), none when no row names one.
        let media = items
            .media_for_rows(&ids_of(true), &shown, stage_ids, viewer, language, |uri| {
                storage.public_url(uri)
            })
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "reading gather rows' media failed");
                HashMap::new()
            });
        let found = match items
            .files_for_rows(&ids, &shown, language, |uri| storage.public_url(uri))
            .await
        {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "resolving gather row files failed");
                HashMap::new()
            }
        };

        for (index, item_id, named) in wanted {
            let mut by_field = serde_json::Map::new();
            for (name, is_media, ids) in named {
                if is_media {
                    let entries: Vec<serde_json::Value> =
                        ids.iter().filter_map(|id| media.get(id).cloned()).collect();
                    if !entries.is_empty() {
                        by_field.insert(name, serde_json::Value::Array(entries));
                    }
                    continue;
                }
                let entries: Vec<serde_json::Value> = ids
                    .iter()
                    .filter_map(|id| found.get(id))
                    .filter(|file| viewer.is_admin() || file.referenced_by.contains(&item_id))
                    .map(|file| file.entry.clone())
                    .collect();
                if !entries.is_empty() {
                    by_field.insert(name, serde_json::Value::Array(entries));
                }
            }
            if !by_field.is_empty()
                && let Some(object) = rows[index].as_object_mut()
                && !object.contains_key("files")
            {
                object.insert("files".to_string(), serde_json::Value::Object(by_field));
            }
        }
    }

    /// Take out of each row the links to items `viewer` may not view: the
    /// `Link` values of its own item's type in `fields`, and a column that is
    /// such a value on its own, which is its JSON as text whatever the gather
    /// calls it. The others stay
    /// as they are stored; whatever draws the row gives them their address
    /// ([`crate::display::link_targets`]). No statement when no row has one.
    ///
    /// The columns of a comment or a profile are read by the fields `field_map` says they are:
    /// a list of links loses the hidden ones, and what is no `Link` stays, whatever
    /// it looks like ([`link_columns`]).
    async fn drop_hidden_links(
        &self,
        rows: &mut [serde_json::Value],
        row_items: &[access::RowItem],
        field_map: &[(String, String)],
        viewer: &UserContext,
    ) {
        use crate::content::field_value::{form_values, link_target};
        use crate::display::link_targets;

        let (Some(items), Some(types)) = (self.item_access.get(), self.content_types.get()) else {
            return;
        };
        // The rows whose columns are read by the field each is of.
        let by_field = |item: &access::RowItem| {
            item.holds_a_profile() || item.kind == crate::content::kind::COMMENT_CODE
        };
        let mut link_fields: HashMap<&str, Vec<trovato_sdk::types::FieldDefinition>> =
            HashMap::new();
        let mut named = std::collections::BTreeSet::new();
        for (row, item) in rows.iter().zip(row_items) {
            // Most rows have none, which their type need not be asked about.
            if !holds_item_link(row)
                && !(by_field(item) && !link_columns(row, field_map, &[]).is_empty())
            {
                continue;
            }
            if !link_fields.contains_key(item.fields_of()) {
                let mut fields = types
                    .get_or_load(item.fields_of())
                    .await
                    .ok()
                    .flatten()
                    .map(|def| def.fields)
                    .unwrap_or_default();
                if !by_field(item) {
                    fields.retain(|f| matches!(f.field_type, trovato_sdk::types::FieldType::Link));
                }
                link_fields.insert(item.fields_of(), fields);
            }
            let fields = &link_fields[item.fields_of()];
            if by_field(item) {
                for (_, column) in link_columns(row, field_map, fields) {
                    named.extend(
                        form_values(Some(&column))
                            .into_iter()
                            .filter_map(link_target),
                    );
                }
            } else if !fields.is_empty()
                && let Some(columns) = row.as_object()
            {
                named.extend(columns.values().filter_map(link_column));
            }
            if let Some(whole) = row.get("fields") {
                link_targets::named(whole, fields, &mut named);
            }
        }
        if named.is_empty() {
            return;
        }
        let shown = link_targets::viewable(items, viewer, &named).await;
        for (row, item) in rows.iter_mut().zip(row_items) {
            let Some(fields) = link_fields.get(item.fields_of()) else {
                continue;
            };
            if by_field(item) {
                for (key, mut column) in link_columns(row, field_map, fields) {
                    let hidden = |v: &serde_json::Value| {
                        link_target(v).is_some_and(|id| !shown.contains(&id))
                    };
                    if !form_values(Some(&column)).into_iter().any(hidden) {
                        continue;
                    }
                    if let Some(values) = column.as_array_mut() {
                        values.retain(|value| !hidden(value));
                    }
                    let left = column.as_array().is_some_and(|values| !values.is_empty());
                    if let Some(columns) = row.as_object_mut() {
                        if left {
                            columns.insert(key, serde_json::Value::String(column.to_string()));
                        } else {
                            columns.remove(&key);
                        }
                    }
                }
            } else if !fields.is_empty()
                && let Some(columns) = row.as_object_mut()
            {
                columns.retain(|_, value| link_column(value).is_none_or(|id| shown.contains(&id)));
            }
            if let Some(whole) = row.get_mut("fields") {
                link_targets::drop_hidden(whole, fields, &shown);
            }
        }
    }

    /// [`Self::resolve_row_urls`]'s analog for a `category_term` gather (B185):
    /// give each term row a `url`. The address a term is served at is the page
    /// of the gather route that maps its category through `tag_category`, else
    /// its JSON resource `/api/v1/tag/{id}`; a `url_alias` whose source is that
    /// address replaces it, as an item's alias replaces `/item/{id}`. Each is
    /// prefixed for the request's active language.
    ///
    /// `projection` is the explicit field list the rows were read with (empty
    /// for a whole row). A row from a list that did not ask for the term's
    /// `category_id` or `slug` gets them from one query for the page; a key
    /// the read asked for and the row lacks was withheld by field access, so
    /// it is never read back, and a term without a usable slug links to its
    /// resource instead. The category's route is searched once per page.
    async fn resolve_term_row_urls(
        &self,
        rows: &mut [serde_json::Value],
        projection: &[String],
        stage_ids: &[Uuid],
        context: &QueryContext,
    ) {
        if rows.is_empty() {
            return;
        }

        let omitted = |key: &str| term_key_omitted(projection, key);
        let mut stored: HashMap<String, (String, Option<String>)> = HashMap::new();
        if omitted("category_id") || omitted("slug") {
            let ids: Vec<Uuid> = rows
                .iter()
                .filter_map(row_id)
                .filter_map(|id| id.parse().ok())
                .collect();
            if !ids.is_empty() {
                match sqlx::query_as::<_, (Uuid, String, Option<String>)>(
                    "SELECT id, category_id, slug FROM category_tag_rows WHERE id = ANY($1)",
                )
                .bind(&ids)
                .fetch_all(&self.pool)
                .await
                {
                    Ok(found) => {
                        stored = found
                            .into_iter()
                            .map(|(id, category, slug)| (id.to_string(), (category, slug)))
                            .collect();
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to read term slugs for gather row URLs");
                    }
                }
            }
        }

        let mut routes: HashMap<String, Option<(String, String)>> = HashMap::new();
        let mut targets: Vec<(usize, String)> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let Some(id) = row_id(row) else { continue };
            let read = |key: &str| term_row_text(row, key, projection, stored.get(&id));
            let routed = read("category_id")
                .zip(read("slug").filter(|s| !s.trim().is_empty()))
                .and_then(|(category, slug)| {
                    routes
                        .entry(category.clone())
                        .or_insert_with(|| self.tag_route(&category))
                        .as_ref()
                        .map(|(path, placeholder)| path.replace(placeholder, &slug))
                });
            targets.push((index, routed.unwrap_or_else(|| format!("/api/v1/tag/{id}"))));
        }
        if targets.is_empty() {
            return;
        }

        let sources: Vec<String> = targets.iter().map(|(_, target)| target.clone()).collect();
        let language = context.language.as_deref().unwrap_or("en");
        let aliases =
            UrlAlias::canonical_aliases_for_stages(&self.pool, &sources, stage_ids, language)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "failed to resolve term gather row aliases");
                    HashMap::new()
                });

        let prefix = crate::i18n::request_language_prefix();
        for (index, target) in targets {
            let url = aliases.get(&target).cloned().unwrap_or(target);
            if let Some(object) = rows[index].as_object_mut() {
                object.insert(
                    "url".to_string(),
                    serde_json::Value::String(format!("{prefix}{url}")),
                );
            }
        }
    }

    /// How this read of an item gather is paged ([`access::PagePath`]). Only
    /// a read of a stage other than Live asks the database, for the stages,
    /// and in the page's own snapshot: a stage made Internal in between would
    /// otherwise show the items saved to it since.
    async fn page_path(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        items: &ItemService,
        viewer: &UserContext,
        published_only: bool,
        stage_aware: bool,
        lists: access::ListedKinds,
        stage_ids: &[Uuid],
    ) -> Result<access::PagePath> {
        let plugins_vote = items.plugins_vote_on_access();
        let needs_stages = !(plugins_vote && access::votes_count(viewer, published_only))
            && stage_aware
            && !viewer.is_admin()
            && stage_ids.iter().any(|id| *id != LIVE_STAGE_ID);
        let known = if needs_stages {
            Stage::list_all(&mut **tx).await?
        } else {
            Vec::new()
        };
        Ok(access::PagePath::choose(
            plugins_vote,
            published_only,
            stage_aware,
            lists,
            viewer,
            stage_ids,
            &known,
        ))
    }

    /// One page of rows with no access pass: an item gather whose predicate
    /// is the whole access rule, an unwired test harness, and a plugin's own
    /// table.
    async fn fetch_window(
        builder: &GatherQueryBuilder,
        start: u64,
        per_page: u32,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<access::ItemRows> {
        let main_sql = builder.build_window(start, u64::from(per_page));
        let mut rows: Vec<serde_json::Value> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT row_to_json(t) FROM ({main_sql}) t"
        )))
        .fetch_all(&mut **tx)
        .await
        .context("failed to execute main query")?;
        if builder.is_item_table() {
            return Ok(access::ItemRows::from_projected(rows));
        }
        for object in rows.iter_mut().filter_map(serde_json::Value::as_object_mut) {
            object.remove(field_sql::COPY_COLUMN);
        }
        Ok(access::ItemRows::not_items(rows))
    }

    /// Replace each `url` filter with the items its paths name
    /// (`docs/design/plugin-query-surface.md` section 4).
    ///
    /// `url` is the key every item row comes back with, so it is also the key a
    /// lookup by address is written against. Each path is resolved against
    /// `url_alias` for this read's stages and language, in one query for the
    /// whole definition; `/item/{uuid}` names its item directly. The filter
    /// becomes `id in (...)`, and a path that names nothing contributes the nil
    /// id, which no item has, so it matches nothing rather than everything.
    async fn resolve_url_filters(
        &self,
        mut definition: QueryDefinition,
        stage_ids: &[Uuid],
        context: &QueryContext,
    ) -> Result<QueryDefinition> {
        if definition.base_table != "item"
            || definition.record_type.is_some()
            || !definition.all_filters().iter().any(|f| is_url_filter(f))
        {
            return Ok(definition);
        }

        // A URL filter becomes an `id` "in" filter below. An "as listed"
        // sort orders by the first such filter, which must stay the one the
        // gather names its ids in: the URL filters go after the others (the
        // filters are ANDed, so their order changes no row).
        if definition.sorts.iter().any(|s| s.as_listed) {
            let (urls, others): (Vec<QueryFilter>, Vec<QueryFilter>) =
                std::mem::take(&mut definition.filters)
                    .into_iter()
                    .partition(is_url_filter);
            definition.filters = others;
            definition.filters.extend(urls);
        }

        let mut paths: Vec<String> = Vec::new();
        for filter in definition
            .all_filters()
            .into_iter()
            .filter(|f| is_url_filter(f))
        {
            paths.extend(url_filter_paths(filter)?);
        }
        let aliases: Vec<String> = paths
            .iter()
            .filter(|p| item_path_id(p).is_none())
            .cloned()
            .collect();
        let language = context.language.as_deref().unwrap_or("en");
        let sources = UrlAlias::sources_for_aliases(&self.pool, &aliases, stage_ids, language)
            .await
            .context("failed to resolve url filters")?;

        for filter in definition
            .all_filters_mut()
            .into_iter()
            .filter(|f| is_url_filter(f))
        {
            let mut ids: Vec<FilterValue> = url_filter_paths(filter)?
                .iter()
                .filter_map(|p| {
                    item_path_id(p).or_else(|| sources.get(p).and_then(|s| item_path_id(s)))
                })
                .map(FilterValue::Uuid)
                .collect();
            if ids.is_empty() {
                ids.push(FilterValue::Uuid(Uuid::nil()));
            }
            filter.field = "id".to_string();
            filter.operator = FilterOperator::In;
            filter.value = FilterValue::List(ids);
        }
        Ok(definition)
    }

    /// Whether every field is hidden from `viewer` ([`ItemService::hides_every_field`]).
    /// Of a gather that reaches comments the guards are asked about those first, before
    /// a filter gets its reader's value: one that fails while it answers is then as one
    /// that is missing.
    async fn fields_closed(
        &self,
        definition: &QueryDefinition,
        viewer: &UserContext,
    ) -> Result<bool> {
        let Some(items) = self.item_access.get().filter(|_| !viewer.is_admin()) else {
            return Ok(false);
        };
        if reaches_comments(definition) && !items.hides_every_field(viewer) {
            self.hidden_comment_fields(viewer, false).await?;
        }
        Ok(items.hides_every_field(viewer))
    }

    /// The query builder for `builder_def`, with everything a read of it as
    /// `viewer` needs: the field kinds and indexes, the group rules and the
    /// site's walls. A page reads through it and so does a background export.
    /// `closed` says that every field is hidden from the viewer and
    /// [`Self::drop_field_steering`] took out what they could steer by.
    #[allow(clippy::too_many_arguments)] // One read's every input; a struct would only rename them.
    async fn query_builder(
        &self,
        builder_def: QueryDefinition,
        record_ctx: Option<&RecordContext>,
        plain_rows: bool,
        viewer: &UserContext,
        stage_ids: &[Uuid],
        context: &QueryContext,
        closed: bool,
    ) -> Result<(GatherQueryBuilder, HashSet<String>)> {
        // Each field read through its kind's reader, the expression its index
        // covers (B207). A record gather's fields are its own columns.
        // The tag fields come back with the builder, for a tag page's cursor
        // plan (BG11 part 7).
        let (field_kinds, tag_fields) = if record_ctx.is_none() && builder_def.base_table == "item"
        {
            self.load_content_type(builder_def.item_type.as_deref())
                .await;
            self.field_reading(builder_def.item_type.as_deref())
        } else {
            (HashMap::new(), HashSet::new())
        };
        // What a translation leaves to its original, when one is laid over.
        let parts = match self.content_types.get() {
            Some(types)
                if context.language.is_some()
                    && record_ctx.is_none()
                    && builder_def.base_table == "item" =>
            {
                types.translated_parts(builder_def.item_type.as_deref())
            }
            _ => std::collections::BTreeMap::new(),
        };
        let (served, type_gin) = match (record_ctx, builder_def.item_type.as_deref()) {
            (None, Some(t)) if builder_def.base_table == "item" => self.served_as(t, &field_kinds),
            _ => (HashSet::new(), false),
        };

        // Group rules (B298a) inside the query, from the same rule source the
        // post fetch `check_access` pass reads. `None` when no group type
        // governs the queried item types: the SQL is then what it was.
        let group_predicate = match self.item_access.get() {
            Some(items)
                if record_ctx.is_none() && !plain_rows && builder_def.base_table == "item" =>
            {
                let queried = builder_def.item_type.clone().map(|t| vec![t]);
                let predicate = items
                    .group_rules()
                    .predicate_expr("view", viewer, queried.as_deref())
                    .await?;
                // A network wide gather on the network host lists every
                // site's rows, but the rules it reads are the main site's: a
                // row whose site has other rules for its group is left out,
                // failing closed (hosted tenancy part S10).
                if crosses_sites(&builder_def) && !crate::group::skips_group_facts(viewer) {
                    Some(crate::group::GroupPredicate::ruled_as_on_the_main_site(
                        predicate,
                    ))
                } else {
                    predicate
                }
            }
            _ => None,
        };

        // In `host` mode every gather over a per site table lists the
        // request's site only, unless it is network wide and this request is
        // on the network host: a definition that says nothing fails closed.
        // A `category_term` gather reads `category_tag`, a per site table,
        // so its terms are the request's site's too. (The network's workflow
        // stages, which the category API also shows a site, are not listed
        // on a site: failing closed.)
        let tenant_filter = crate::tenant_scope::current().filter(|scope| {
            let kernel_table = record_ctx.is_none_or(|rc| rc.name == CATEGORY_TERM_RECORD_TYPE)
                && crate::tenant_scope::is_per_site_table(&builder_def.base_table);
            // A plugin table declared per site, a record type's included, is
            // the request's site's on a site's own host (BG54a).
            let declared = !scope.network_host
                && crate::tenant_scope::is_declared_site_table(
                    &builder_def.base_table.to_ascii_lowercase(),
                );
            (kernel_table || declared) && !(builder_def.network_wide && scope.network_host)
        });
        // Joins onto a per site table are the request's site's whatever the
        // base table is: a shared base row (a redirect, a record) must not
        // lead to another site's tag or item.
        let join_filter = crate::tenant_scope::current()
            .filter(|scope| !(builder_def.network_wide && scope.network_host));
        // The fields of a joined item are decided by no pass over the rows, and
        // which comments a listing chooses by a field tells what it holds.
        // A plugin's own table joined to `item` too, whose rows no pass filters.
        let every_site = crosses_sites(&builder_def);
        let hidden_comment_fields = if reaches_comments(&builder_def) {
            let nobody = UserContext::anonymous();
            let viewer = context.viewer.as_ref().unwrap_or(&nobody);
            self.hidden_comment_fields(viewer, every_site).await?
        } else {
            Default::default()
        };
        let comment_types = self.comment_type_fields(&builder_def, every_site).await?;
        let item_link_fields = self
            .item_link_fields(&builder_def, &comment_types, every_site)
            .await?;
        // While every field is hidden the comments' own choose rows for the gather's
        // maker, but for one that is hidden by a limit too.
        let mut unchosen = hidden_comment_fields.clone();
        if closed && let Some(items) = self.item_access.get() {
            for (name, fields) in &mut unchosen {
                let limited = items.limited_from(viewer, name, fields, "view").await;
                fields.retain(|f| !is_a_comments_own(f) || limited.contains(f));
            }
        }
        let (searches, comments_read) = self.searches_of(&builder_def, viewer).await?;
        let mut builder = GatherQueryBuilder::new_with_stages(builder_def, stage_ids.to_vec());
        // Outside a request a category's machine name means the main site's, so
        // a list of categories or of tags is the main site's there.
        let main_site = crate::tenant_scope::current().is_none()
            && matches!(
                builder.base_table(),
                "category" | "category_tag" | "category_tag_rows"
            )
            && !builder.network_wide();
        if main_site {
            builder = builder.with_tenant(crate::models::tenant::DEFAULT_TENANT_ID);
        } else if let Some(scope) = tenant_filter {
            builder = builder.with_tenant(scope.tenant);
        } else if let Some(scope) = join_filter {
            builder = builder.with_join_tenant(scope.tenant);
        }
        let builder = builder
            .with_group_predicate(group_predicate)
            .with_extensions(self.extensions.clone())
            .with_language(context.language.clone())
            .with_translated_parts(parts)
            .with_viewer(context.viewer.clone())
            .with_hidden_comment_fields(hidden_comment_fields, unchosen)
            .with_added_comment_fields(added_comment_fields(&comment_types))
            .with_item_link_fields(item_link_fields)
            .with_searches(searches, comments_read)
            .with_record_published(record_ctx.and_then(|c| c.published_column.clone()))
            .with_field_kinds(field_kinds)
            .with_served(served, type_gin)
            .with_access_fields(
                self.item_access
                    .get()
                    .map(|items| items.access_field_declarations())
                    .unwrap_or_default(),
            );
        let mut steered = builder.reads_a_profiles_fields();
        let everywhere = tenant_filter.is_none();
        // One that lists no profile asks nobody about them, unless it may list a
        // translation of one: a plugin that fails about profiles would hide the fields of
        // everything else on the page.
        if let (Some(items), Some(_)) = (self.item_access.get(), &steered)
            && !super::access::ListedKinds::of(builder.definition()).profiles
            && !items.lists_translated_profiles(viewer, everywhere).await
        {
            steered = None;
        }
        let builder = match (self.item_access.get(), steered) {
            (Some(items), Some(by)) => {
                let (shown, refused, those) = match by {
                    SteeredBy::Fields(names) => {
                        let names: HashSet<String> = names.into_iter().collect();
                        (
                            items.shown_profile_fields(viewer).await,
                            items.refused_profile_fields(viewer, Some(&names)).await,
                            Withheld::Everybodys,
                        )
                    }
                    SteeredBy::Anything => {
                        let refused = items.refused_profile_fields(viewer, None).await;
                        (None, refused, Withheld::Others)
                    }
                };
                let withheld = match refused {
                    None => Withheld::Everybodys,
                    Some(refused) if refused.is_empty() => Withheld::Nobodys,
                    Some(_) => those,
                };
                builder
                    .with_shown_profile_fields(shown.unwrap_or_default())
                    .with_profiles_withheld(withheld)
            }
            _ => builder,
        };
        Ok((builder, tag_fields))
    }

    /// What the full text filters of `definition` ask for, by the text of each, and what
    /// they may read of the comments for `viewer`: a listing of items finds one by the
    /// words of its comments, as the site's search does. No statement without such a
    /// filter.
    ///
    /// # Errors
    ///
    /// The comment fields of every site cannot be read.
    async fn searches_of(
        &self,
        definition: &QueryDefinition,
        viewer: &UserContext,
    ) -> Result<(
        HashMap<String, Vec<crate::search::entries::Asked>>,
        crate::search::CommentsRead,
    )> {
        let mut searches = HashMap::new();
        let mut comments = crate::search::CommentsRead::default();
        if definition.base_table != "item" {
            return Ok((searches, comments));
        }
        let every_site = crosses_sites(definition);
        for filter in definition.all_filters() {
            if filter.operator != FilterOperator::FullTextSearch || filter.table_alias.is_some() {
                continue;
            }
            let value = filter.value.as_string().unwrap_or_default();
            let Some(text) = super::full_text_query(&value) else {
                continue;
            };
            if searches.contains_key(&text) {
                continue;
            }
            if searches.is_empty()
                && let Some(items) = self.item_access.get()
            {
                comments = items.comments_read(viewer, every_site).await;
                // A listing over every site shows nobody else what the types of other
                // sites add, and finds nothing by it.
                if every_site
                    && !viewer.is_network_admin()
                    && let crate::search::CommentsRead::Without(hidden) = &mut comments
                {
                    for (name, fields) in
                        added_comment_fields(&self.comment_types_of_every_site().await?)
                    {
                        hidden.entry(name).or_default().extend(fields);
                    }
                }
            }
            // All of them are asked for, so more than one search takes are asked for by
            // several, each of which has to find the item.
            let words: std::collections::BTreeSet<&str> =
                super::full_text_words(&value).into_iter().collect();
            let words: Vec<&str> = words.into_iter().collect();
            let asked = words
                .chunks(crate::search::MAX_WORDS)
                .map(|words| {
                    let pieces = words.iter().map(|w| (w.to_string(), false)).collect();
                    let asked = crate::search::entries::Asked::new(text.clone(), vec![pieces]);
                    if every_site {
                        asked.of_every_site()
                    } else {
                        asked
                    }
                })
                .collect();
            searches.insert(text, asked);
        }
        Ok((searches, comments))
    }

    /// Item-access enforcement with the D-26 over-fetch/geometric-backfill loop.
    ///
    /// Fetches candidate rows in rank order starting at the page's raw offset and
    /// runs the authoritative `check_access` pass over them, backfilling with
    /// geometrically-growing windows when the page underfills, until the page is
    /// full, the source is exhausted, or the hard scan cap is hit. Returns the
    /// visible rows (field-filtered) and the access-capped signal. When the
    /// item-access seam is unwired (a narrow test harness), it degrades to a
    /// single unfiltered window.
    #[allow(clippy::too_many_arguments)] // Threaded query state; a struct would only obscure it.
    async fn fetch_access_filtered(
        &self,
        builder: &GatherQueryBuilder,
        viewer: &UserContext,
        page: u32,
        per_page: u32,
        skip: u64,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        is_star: bool,
        field_map: &[(String, String)],
        whole_fields_keys: &[String],
        output_keys: &[String],
        page_at: Option<&str>,
    ) -> Result<(access::ItemRows, bool, Option<u64>, Option<AccessPaging>)> {
        let Some(items) = self.item_access.get() else {
            // Unwired test harness: no enforcement, single window.
            return Ok((
                Self::fetch_window(
                    builder,
                    skip + u64::from(page.saturating_sub(1)) * u64::from(per_page),
                    per_page,
                    tx,
                )
                .await?,
                false,
                None,
                None,
            ));
        };

        // Every paging decision (where the page starts, each window's size,
        // which rows it keeps, the total and the capped signal) is the
        // planner's (`gather/paging.rs`); SQL only fetches what it names.
        //
        // A pager link past page 1 carries an anchor (`page_at`): how many
        // visible rows lie up to a guard row the viewer sees, bound to this
        // query and viewer by a fingerprint. Where the guard now stands is
        // looked up here, and the viewer must still see it; a page counts on
        // from there, so a reader reaches pages past the first `max_scan`
        // candidates while no request decides more than `max_scan` of them.
        // Hashed only for a request that reads or writes a token.
        let make_fingerprint = || paging::query_fingerprint(&builder.build_window(0, 1), viewer.id);
        let incoming_fingerprint = page_at.map(|_| make_fingerprint());
        let anchor = page_at
            .zip(incoming_fingerprint.as_deref())
            .and_then(|(t, fp)| paging::PageAnchor::from_token(t, fp));
        let request = match anchor {
            Some(anchor) => paging::PageRequest::anchored(page, anchor),
            None => paging::PageRequest::page(page),
        };
        let mut planner = paging::PagePlanner::new(&request, per_page, self.access).after(skip);
        let page_size = per_page.max(1) as usize;

        // The scan names the columns it reads rather than turning each
        // whole row into JSON: `to_jsonb` of the row would decompress every
        // candidate's field document, up to `max_scan` of them a request.
        //
        // When a plugin declared item fields it decides access from (B411),
        // the scan also reads those keys, and only for the declared types,
        // from the column the builder projects them in.
        //
        // They are the kernel's own (`access::ACCESS_COLUMNS`), so nothing the
        // gather calls its fields is read here.
        let pairs: Vec<String> = access::ACCESS_COLUMNS
            .iter()
            .map(|(reserved, _)| *reserved)
            .chain(
                builder
                    .projects_access_fields()
                    .then_some(access::ACCESS_FIELDS_COLUMN),
            )
            .map(|column| format!("'{column}', to_jsonb(t.{column})"))
            .collect();
        let access_object = format!("jsonb_build_object({})", pairs.join(", "));

        if let Some(guard) = planner.guard_lookup() {
            let found = Box::pin(Self::locate_guard(
                builder,
                items,
                viewer,
                tx,
                &access_object,
                guard,
            ))
            .await?;
            planner.confirm_guard(found);
        }

        // What the viewer can see, counted: the candidates' access columns in
        // rank order, one query up to the scan cap, each decided by the same
        // `check_access` the page uses.
        let scan = planner.count_scan();
        let (scanned_candidates, group_aware) = Box::pin(Self::scan_candidates(
            builder,
            items,
            viewer,
            tx,
            &access_object,
            scan,
        ))
        .await?;
        planner.record_count_scan(scanned_candidates);

        let mut visible = Box::pin(Self::read_windows(
            builder,
            items,
            viewer,
            tx,
            &mut planner,
            page_size,
            group_aware,
        ))
        .await?;

        let outcome = planner.outcome();
        let access_capped = outcome.capped;
        let visible_total = outcome.total;
        let retry = outcome
            .next
            .as_ref()
            .filter(|next| next.page == page)
            .and_then(|next| next.anchor);
        let fingerprint = if retry.is_some() || !outcome.anchors.is_empty() {
            incoming_fingerprint.unwrap_or_else(make_fingerprint)
        } else {
            String::new()
        };
        let retry_at = retry.map(|a| a.to_token(&fingerprint));
        let page_at_tokens: std::collections::BTreeMap<u32, String> = outcome
            .anchors
            .iter()
            .map(|(page, anchor)| (*page, anchor.to_token(&fingerprint)))
            .collect();
        let access_paging = AccessPaging {
            total_is_lower_bound: outcome.total_is_lower_bound,
            next: outcome.next.as_ref().map(|next| next.page),
            retry_at,
            page_at: page_at_tokens,
        };

        self.apply_field_filtering(
            tx,
            items,
            viewer,
            builder,
            &mut visible,
            is_star,
            field_map,
            whole_fields_keys,
            output_keys,
        )
        .await;

        Ok((
            visible,
            access_capped,
            Some(visible_total),
            Some(access_paging),
        ))
    }

    /// A tag page by cursor (BG11 part 7, [`super::tag_cursor`]): the rows
    /// of the page the `page_at` cursor names (the first page without one),
    /// read from `item_tag_index` in batches, the first of the page and one
    /// more and each after it twice the one before (a page among many rows
    /// the viewer cannot see runs a handful of statements, not hundreds), each
    /// entry joined to the gather's own query for its item and checked by
    /// `check_access`, until the page and one more visible row are found,
    /// the index ends, or the access pass's scan cap is reached. Returns the
    /// rows in display order (newest first), whether the scan cap stopped the
    /// page short, and the "previous" and "next" links. No total is counted.
    ///
    /// A link only ever names a row the page shows, or the position the page
    /// was asked for, never one the viewer was refused: a page the scan cap
    /// stopped short links on from its last row, and has no link on when it
    /// shows none.
    #[allow(clippy::too_many_arguments)] // Threaded query state, as `fetch_access_filtered`'s.
    async fn fetch_tag_cursor(
        &self,
        builder: &GatherQueryBuilder,
        viewer: &UserContext,
        tag: Uuid,
        per_page: u32,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        is_star: bool,
        field_map: &[(String, String)],
        whole_fields_keys: &[String],
        output_keys: &[String],
        page_at: Option<&str>,
    ) -> Result<(access::ItemRows, bool, super::types::CursorLinks)> {
        use super::tag_cursor::{Cursor, Direction};
        use crate::aggregate::tag_index::{KEYSET_BEFORE_SQL, KEYSET_SQL};

        let given = page_at.and_then(Cursor::from_token);
        let cursor = given.unwrap_or_else(Cursor::first);
        let page_size = per_page.max(1) as usize;
        let want = page_size + 1;
        let max_scan = (self.access.max_scan as usize).max(want);
        // The request's site: the index rows carry the item's site.
        let tenant = crate::tenant_scope::write_tenant();
        let (keyset, order) = match cursor.direction {
            Direction::After => (KEYSET_SQL, "DESC"),
            Direction::Before => (KEYSET_BEFORE_SQL, "ASC"),
        };
        let row_sql = builder.build_for_keyed_item();
        let sql = crate::aggregate::tag_index::page_sql(keyset, &row_sql, order);
        let items = self.item_access.get();
        let group_aware = match items {
            Some(items) => items.groups_may_apply(viewer).await,
            None => false,
        };

        // Visible rows in read order, with their index position and their item.
        let mut kept: Vec<(i64, access::RowItem, serde_json::Value)> = Vec::with_capacity(want);
        let mut boundary = (cursor.created, cursor.item);
        let mut scanned = 0usize;
        let mut ended = false;
        let mut batch_size = want;
        'scan: loop {
            let limit = batch_size.min(max_scan - scanned);
            batch_size = batch_size.saturating_mul(2);
            let batch: Vec<(i64, Uuid, Option<serde_json::Value>)> =
                sqlx::query_as(AssertSqlSafe(sql.clone()))
                    .bind(tenant)
                    .bind(tag)
                    .bind(boundary.0)
                    .bind(boundary.1)
                    .bind(limit as i64)
                    .fetch_all(&mut **tx)
                    .await
                    .context("failed to read a tag page")?;
            let got = batch.len();
            let batch_items: Vec<Option<crate::models::Item>> = batch
                .iter()
                .map(|(_, _, row)| row.as_ref().and_then(access::access_item_from_row))
                .collect();
            let groups = match items {
                Some(items) if group_aware => {
                    Some(items.group_prefetch(tx, &batch_items, "view", viewer).await)
                }
                _ => None,
            };
            for ((created, id, row), item) in batch.into_iter().zip(&batch_items) {
                scanned += 1;
                boundary = (created, id);
                // A row we cannot reconstruct cannot be access-checked: deny.
                let allowed = match (items, item, &groups) {
                    (Some(items), Some(item), Some(groups)) => items
                        .check_access_prefetched(item, "view", viewer, groups, None)
                        .await
                        .unwrap_or(false),
                    (Some(items), Some(item), None) => items
                        .check_access(item, "view", viewer)
                        .await
                        .unwrap_or(false),
                    (None, Some(_), _) => true,
                    (_, None, _) => false,
                };
                if let (true, Some(mut row), Some(item)) = (allowed, row, item) {
                    access::strip_reserved_columns(&mut row);
                    kept.push((created, item.into(), row));
                    if kept.len() >= want {
                        break 'scan;
                    }
                }
            }
            if got < limit {
                ended = true;
                break;
            }
            if scanned >= max_scan {
                break;
            }
        }

        let more = kept.len() >= want;
        let capped = !more && !ended;
        kept.truncate(page_size);
        let at = |direction: Direction, (created, item): (i64, Uuid)| {
            Some(
                Cursor {
                    direction,
                    created,
                    item,
                }
                .to_token(),
            )
        };
        let position = |row: Option<&(i64, access::RowItem, serde_json::Value)>| {
            row.map_or((cursor.created, cursor.item), |(c, i, _)| (*c, i.id))
        };
        // On past the page: from its last row, when more rows follow or the
        // scan cap stopped it short. A capped page with no row has nowhere to
        // link on from that the viewer may know.
        let further =
            |last: Option<&(i64, access::RowItem, serde_json::Value)>, direction| match last {
                Some(row) if more || capped => at(direction, position(Some(row))),
                _ => None,
            };
        let links = match cursor.direction {
            Direction::After => super::types::CursorLinks {
                prev: given.and_then(|_| at(Direction::Before, position(kept.first()))),
                next: further(kept.last(), Direction::After),
            },
            Direction::Before => {
                // Read oldest first: the page shows them newest first.
                kept.reverse();
                super::types::CursorLinks {
                    prev: further(kept.first(), Direction::Before),
                    next: at(Direction::After, position(kept.last())),
                }
            }
        };

        let mut visible = access::ItemRows::default();
        for (_, item, row) in kept {
            visible.push(row, item);
        }
        if let Some(items) = items {
            self.apply_field_filtering(
                tx,
                items,
                viewer,
                builder,
                &mut visible,
                is_star,
                field_map,
                whole_fields_keys,
                output_keys,
            )
            .await;
        }
        Ok((visible, capped, links))
    }

    /// Where an anchor's guard row stands among the candidates now, and
    /// whether `viewer` still sees it (B399); `None` when it is no longer a
    /// candidate. Its own function so the access pass's poll frame stays
    /// small: a debug build's test threads nest whole requests in one stack.
    async fn locate_guard(
        builder: &GatherQueryBuilder,
        items: &ItemService,
        viewer: &UserContext,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        access_object: &str,
        guard: Uuid,
    ) -> Result<Option<(u64, bool)>> {
        // Its position among all the candidates, in rank order, and its
        // access columns, so the viewer's sight of it is checked again.
        let all_sql = builder.build_window(0, i64::MAX as u64);
        let row: Option<(i64, serde_json::Value)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT t._page_position, {access_object} FROM \
             (SELECT s.*, row_number() OVER () - 1 AS _page_position FROM ({all_sql}) s) t \
             WHERE t.{id} = $1 LIMIT 1",
            id = access::ACCESS_ID_COLUMN
        )))
        .bind(guard)
        .fetch_optional(&mut **tx)
        .await
        .context("failed to execute page anchor lookup")?;
        Ok(match row {
            Some((position, columns)) => {
                let visible = match access::access_item_from_row(&columns) {
                    Some(item) => items
                        .check_access(&item, "view", viewer)
                        .await
                        .unwrap_or(false),
                    None => false,
                };
                u64::try_from(position).ok().map(|p| (p, visible))
            }
            None => None,
        })
    }

    /// The counting scan (B399): the access columns of the candidates in
    /// `scan`, in rank order, each decided by `check_access`; and whether
    /// group rules can apply to `viewer`, which the windows reuse.
    async fn scan_candidates(
        builder: &GatherQueryBuilder,
        items: &ItemService,
        viewer: &UserContext,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        access_object: &str,
        scan: paging::Window,
    ) -> Result<(Vec<paging::Candidate>, bool)> {
        let scan_sql = builder.build_window(scan.offset, scan.limit);
        let candidates: Vec<serde_json::Value> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT {access_object} FROM ({scan_sql}) t"
        )))
        .fetch_all(&mut **tx)
        .await
        .context("failed to execute access count query")?;
        // When group rules can apply, one batch check: the group facts for
        // every candidate come from one query on this transaction (B298a),
        // not one per row. Otherwise each candidate is checked as it is
        // read, holding one reconstructed row at a time, as before groups.
        let group_aware = items.groups_may_apply(viewer).await;
        // Comments are a batch too: the items they are on are read once.
        let comments = access::ListedKinds::of(builder.definition()).comments;
        let mut scanned_candidates: Vec<paging::Candidate> = Vec::with_capacity(candidates.len());
        if group_aware || comments {
            let candidate_items: Vec<Option<crate::models::Item>> = candidates
                .iter()
                .map(access::access_item_from_row)
                .collect();
            let access =
                access::ViewAccess::prepare(items, viewer, tx, &candidate_items, group_aware).await;
            for item in &candidate_items {
                let visible = access.allows(item.as_ref()).await;
                scanned_candidates.push(paging::Candidate {
                    id: item.as_ref().map(|i| i.id).unwrap_or_default(),
                    visible,
                });
            }
        } else {
            for row in &candidates {
                let item = access::access_item_from_row(row);
                let visible = match &item {
                    Some(item) => items
                        .check_access(item, "view", viewer)
                        .await
                        .unwrap_or(false),
                    None => false,
                };
                scanned_candidates.push(paging::Candidate {
                    id: item.map(|i| i.id).unwrap_or_default(),
                    visible,
                });
            }
        }
        Ok((scanned_candidates, group_aware))
    }

    /// Read the windows `planner` names and offer it each row (B399),
    /// returning the rows the page keeps, each with its item.
    async fn read_windows(
        builder: &GatherQueryBuilder,
        items: &ItemService,
        viewer: &UserContext,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        planner: &mut paging::PagePlanner,
        page_size: usize,
        group_aware: bool,
    ) -> Result<access::ItemRows> {
        // The item of each visible row is kept beside it, whatever the
        // projection shows as `id` or `type`: the field decisions need both.
        let mut visible = access::ItemRows {
            rows: Vec::with_capacity(page_size),
            items: Vec::with_capacity(page_size),
        };

        while let Some(window) = planner.next_window() {
            let main_sql = builder.build_window(window.offset, window.limit);
            let batch: Vec<serde_json::Value> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT row_to_json(t) FROM ({main_sql}) t"
            )))
            .fetch_all(&mut **tx)
            .await
            .context("failed to execute main query window")?;
            let batch_items: Vec<Option<crate::models::Item>> =
                batch.iter().map(access::access_item_from_row).collect();
            let got = batch.len() as u64;

            // A row we cannot reconstruct cannot be access-checked → drop
            // (deny). The authoritative check_access catches plugin denies,
            // the authenticated role tier the SQL predicate omits, and group
            // rules again, as defence in depth.
            let access =
                access::ViewAccess::prepare(items, viewer, tx, &batch_items, group_aware).await;
            for (mut row, item) in batch.into_iter().zip(&batch_items) {
                if planner.page_full() {
                    break;
                }
                let allowed = access.allows(item.as_ref()).await;
                let kept = planner.offer(item.as_ref().map_or(Uuid::nil(), |i| i.id), allowed);
                if kept && let Some(item) = item {
                    access::strip_reserved_columns(&mut row);
                    visible.push(row, item.into());
                }
            }
            planner.end_window(window.limit, got);
        }
        Ok(visible)
    }

    /// The fields of each comment type that `viewer` may not see; a comment type
    /// with none is not in it.
    ///
    /// Of a gather that lists the comments of every site (`every_site`,
    /// [`crosses_sites`]) those are all the fields any site's comment types add,
    /// for everyone but an administrator of the network: the types this request
    /// reads are the main site's, which say nothing of another site's own. What
    /// those types decide of the fields every comment has holds too: a limit on
    /// the text from a release that offered one, and a plugin's answer.
    ///
    /// # Errors
    ///
    /// When a comment type cannot be read: what it hides is not known then, and
    /// no row is told.
    async fn hidden_comment_fields(
        &self,
        viewer: &UserContext,
        every_site: bool,
    ) -> Result<std::collections::BTreeMap<String, Vec<String>>> {
        let mut hidden = std::collections::BTreeMap::<String, Vec<String>>::new();
        if every_site {
            if viewer.is_network_admin() {
                return Ok(hidden);
            }
            hidden = added_comment_fields(&self.comment_types_of_every_site().await?);
            hidden.retain(|_, fields| !fields.is_empty());
        }
        let (Some(items), Some(types)) = (self.item_access.get(), self.content_types.get()) else {
            return Ok(hidden);
        };
        for comment_type in types.comment_types().await? {
            let names: Vec<String> = comment_type
                .fields
                .into_iter()
                .map(|f| f.field_name)
                .filter(|name| !every_site || is_a_comments_own(name))
                .collect();
            let of_type: Vec<String> = items
                .field_access_decisions(viewer, &comment_type.machine_name, &names, "view")
                .await
                .into_iter()
                .filter(|(_, seen)| !seen)
                .map(|(name, _)| name)
                .collect();
            if !of_type.is_empty() {
                let hidden = hidden.entry(comment_type.machine_name).or_default();
                hidden.extend(of_type);
            }
        }
        Ok(hidden)
    }

    /// The comment types `definition` may read a field of, with their fields: those this
    /// request reads, or every site's (`every_site`), where one name may be the type of
    /// several. None when it reaches no comment.
    ///
    /// # Errors
    ///
    /// When a comment type cannot be read.
    pub(super) async fn comment_type_fields(
        &self,
        definition: &QueryDefinition,
        every_site: bool,
    ) -> Result<CommentTypes> {
        if !reaches_comments(definition) {
            return Ok(Vec::new());
        }
        if every_site {
            return self.comment_types_of_every_site().await;
        }
        let Some(types) = self.content_types.get() else {
            return Ok(Vec::new());
        };
        let types = types.comment_types().await?.into_iter();
        Ok(types.map(|t| (t.machine_name, t.fields)).collect())
    }

    /// Every site's comment types, with their fields.
    async fn comment_types_of_every_site(&self) -> Result<CommentTypes> {
        use crate::content::type_registry::definitions_of;
        let kind = crate::content::kind::COMMENT_KIND;
        let types = crate::models::ItemType::types_of_every_site(&self.pool, kind).await?;
        let types = types.into_iter();
        Ok(types
            .map(|(_, name, settings)| (name, definitions_of(&settings)))
            .collect())
    }

    /// The `Link` fields of the comments of `comment_types`, and of the profiles
    /// `definition` lists or whose translations it may: of this request's type, or of
    /// every site's (`every_site`).
    ///
    /// # Errors
    ///
    /// When the type of a profile cannot be read: which of its fields are links is not
    /// known then, and no row is told.
    pub(super) async fn item_link_fields(
        &self,
        definition: &QueryDefinition,
        comment_types: &CommentTypes,
        every_site: bool,
    ) -> Result<ItemLinkFields> {
        use crate::content::kind::{PROFILE_KIND, PROFILE_TYPE};
        let mut links = ItemLinkFields::default();
        for (name, fields) in comment_types {
            links.of_comments(name, fields);
        }
        let may = MayHold::base_of(definition);
        if !(may.profiles || may.translations) {
            return Ok(links);
        }
        if every_site {
            let types = crate::models::ItemType::types_of_every_site(&self.pool, PROFILE_KIND);
            for (owner, _, settings) in types.await? {
                let fields = crate::content::type_registry::definitions_of(&settings);
                links.of_profiles(owner, &fields);
            }
        } else if let Some(types) = self.content_types.get()
            && let Some(profile) = types.get_or_load(PROFILE_TYPE).await?
        {
            links.of_profiles(None, &profile.fields);
        }
        Ok(links)
    }

    /// Tier-2 field-level filtering over the visible page (Story 3.4 AC-2).
    ///
    /// The group facts of the page are read once and the tap is dispatched
    /// once per **distinct (type, group context)** (B485b), never once per row
    /// when rows share a context ([`ItemService::field_access_decisions_page`]):
    /// a viewer who holds different roles in the groups of two rows gets a
    /// different decision on each. Both are the row's own item's, which `page`
    /// holds beside each row, never what the row shows as `id` or `type`.
    /// For `SELECT item.*` rows, denied keys are dropped from the row's `fields`
    /// object. For explicit-field gathers, each row is rebuilt to only its
    /// originally-requested output keys minus denied dynamic fields. A
    /// projection of the whole `fields` column is filtered like `item.*`: its
    /// nested object loses the denied keys.
    ///
    /// Of a comment in a listing of every site no field but its own is shown to
    /// anyone but an administrator of the network
    /// ([`Self::hidden_comment_fields`]).
    #[allow(clippy::too_many_arguments)] // Threaded query state; a struct would only obscure it.
    async fn apply_field_filtering(
        &self,
        db: &mut sqlx::PgConnection,
        items: &ItemService,
        viewer: &UserContext,
        builder: &GatherQueryBuilder,
        page: &mut access::ItemRows,
        is_star: bool,
        field_map: &[(String, String)],
        whole_fields_keys: &[String],
        output_keys: &[String],
    ) {
        if page.rows.is_empty() {
            return;
        }

        // The field names to decide for each row.
        let asked: Vec<(Uuid, String, Vec<String>)> = page
            .rows
            .iter()
            .zip(&page.items)
            .map(|(row, item)| {
                let names =
                    access::field_names_to_decide(row, is_star, field_map, whole_fields_keys);
                (item.id, item.item_type.clone(), names)
            })
            .collect();

        let rows = page
            .items
            .iter()
            .map(|item| (item.id, item.item_type.as_str(), item.author_id));
        let every_site = builder.definition().network_wide;
        let profiles = ItemService::profile_rows(&mut *db, rows, viewer, every_site).await;
        for item in &mut page.items {
            item.of_profile = profiles.is_translated(item.id);
        }
        // A `false` decision means "drop this field".
        let mut decisions = items
            .field_access_decisions_page_on(&mut *db, viewer, &asked, "view", &profiles)
            .await;
        if crosses_sites(builder.definition()) {
            // An administrator of the network is shown the fields the site's own
            // type of the name may have, which the types of this request do not.
            // The builder has them: they are not read again, which would take a
            // second connection while this one is held.
            let sees_all = viewer.is_network_admin();
            let comments = page
                .items
                .iter()
                .map(|i| i.kind == crate::content::kind::COMMENT_CODE);
            for ((decided, (_, item_type, names)), comment) in
                decisions.iter_mut().zip(&asked).zip(comments)
            {
                for name in names.iter().filter(|n| comment && !is_a_comments_own(n)) {
                    let shown = sees_all && builder.a_comment_type_adds(item_type, name);
                    decided.insert(name.clone(), shown);
                }
            }
            // The same of profiles and their translations, by the site each is of.
            for (decided, (id, _, names)) in decisions.iter_mut().zip(&asked) {
                if let Some(site) = profiles.site_of(*id) {
                    let shown = |name: &String| (name.clone(), builder.a_profile_has(site, name));
                    decided.extend(names.iter().map(shown));
                }
            }
        }

        // The search vector is the words of every field in one column, which no
        // decision about one of them can take apart. A comment's is never given: it is
        // the site's search that reads it.
        let hides = items.fields_may_be_hidden(viewer);
        for (row, item) in page.rows.iter_mut().zip(&page.items) {
            if (hides || item.kind == crate::content::kind::COMMENT_CODE)
                && let Some(row) = row.as_object_mut()
            {
                row.remove("search_vector");
            }
        }

        for (row, decisions) in page.rows.iter_mut().zip(&decisions) {
            access::filter_row_fields(
                row,
                is_star,
                field_map,
                whole_fields_keys,
                output_keys,
                Some(decisions),
            );
        }
    }

    /// Resolve a lightweight-record gather (P11g / D-54).
    ///
    /// When `definition.record_type` names a registered record type, rewrite the
    /// definition to target the record's table — `base_table` set, `item_type`
    /// cleared (records have no `type` column), `stage_aware` cleared (no
    /// `stage_id`) — and translate every filter/sort/projection **logical** field
    /// name through the record's field map to its physical column or JSONB path.
    /// Returns the [`RecordContext`] the builder (published predicate) and the
    /// field-access pass need. Returns `Ok(None)` for an Item gather (definition
    /// untouched). Errors if a `record_type` is named but not registered — a
    /// misconfigured gather must fail closed, not silently query the wrong table.
    fn resolve_record_context(
        &self,
        definition: &mut QueryDefinition,
    ) -> Result<Option<RecordContext>> {
        let Some(record_name) = definition.record_type.clone() else {
            return Ok(None);
        };
        let def = self
            .record_types
            .get()
            .and_then(|registry| registry.get(&record_name));
        let Some(def) = def else {
            anyhow::bail!("gather references unknown lightweight-record type '{record_name}'");
        };

        definition.base_table = def.table.clone();
        definition.item_type = None;
        definition.stage_aware = false;

        for filter in definition
            .all_filters_mut()
            .into_iter()
            .filter(|f| f.table_alias.is_none())
        {
            if let Some(target) = def.resolve_field(&filter.field) {
                filter.field = target.to_string();
            }
        }
        for sort in &mut definition
            .sorts
            .iter_mut()
            .filter(|s| s.table_alias.is_none())
        {
            if let Some(target) = def.resolve_field(&sort.field) {
                sort.field = target.to_string();
            }
        }
        // A field the record type does not declare is never selected. Saving
        // and importing refuse one (`undeclared_record_fields`); a gather
        // stored before that rule, or a definition that never passed a save,
        // runs without it.
        for field in drop_undeclared_record_fields(definition, def) {
            self.warn_undeclared_once(&record_name, &field);
        }

        let mut listed_keys = Vec::new();
        for field in definition
            .fields
            .iter_mut()
            .filter(|f| f.table_alias.is_none())
        {
            let logical = def.logical_field(&field.field_name).map(str::to_string);
            if let Some(target) = def.resolve_field(&field.field_name) {
                field.field_name = target.to_string();
            }
            if let Some(logical) = logical {
                listed_keys.push((logical, result_column_name(field.result_key()).to_string()));
            }
        }

        // No fields listed selects the whole row (`SELECT table.*`), so the
        // page is projected onto what the record type declares.
        let projection = definition.fields.is_empty().then(|| record_projection(def));

        Ok(Some(RecordContext {
            name: record_name,
            published_column: def.published_column.clone(),
            field_targets: def.field_map.clone(),
            id_column: def.id_column.clone(),
            title_column: def.title_column.clone(),
            created_column: def.created_column.clone(),
            changed_column: def.changed_column.clone(),
            projection,
            listed_keys,
        }))
    }

    /// The bound category of a `category_term` gather (B185): the value of a
    /// top-level `category_id = <value>` filter. Top-level filters are always
    /// ANDed with everything else, so this constrains every returned term; a
    /// filter inside a group (which may sit under an OR) never counts.
    ///
    /// Only a filter on the base table counts: one on a joined relationship
    /// constrains the joined rows, not the listed terms.
    fn term_category_of(definition: &QueryDefinition) -> Option<String> {
        definition
            .filters
            .iter()
            .find_map(|f| Self::bound_category(f, "category_id"))
    }

    /// The category `filter` binds the listed terms to: an equality on
    /// `field` of the base table with one non-empty scalar value. Save time
    /// (logical `category`) and run time (physical `category_id`) both ask
    /// this, so a definition that saves is one that runs.
    fn bound_category(filter: &QueryFilter, field: &str) -> Option<String> {
        (filter.field == field
            && filter.table_alias.is_none()
            && filter.operator == FilterOperator::Equals)
            .then(|| filter.value.as_string())
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Refuse a `category_term` gather (B185) with no bound filter on its
    /// category, and return the bound category id for one that has it.
    ///
    /// `category_tag` holds every vocabulary's terms in one shared table, so a
    /// gather with no `category` constraint would list them all together
    /// rather than one vocabulary. Checked here, after
    /// [`Self::resolve_record_context`] has rewritten the logical `category`
    /// filter field to its physical `category_id` column, and after exposed
    /// filters are already resolved (an exposed-but-unanswered `category`
    /// filter has by now been dropped, see
    /// [`Self::resolve_exposed_filters`]), so a gather that only *looks*
    /// filtered at save time but leaves the choice to an unanswered exposed
    /// filter is refused too. Only a top-level equality counts, the same rule
    /// save-time validation applies. `Ok(None)` for every other gather.
    fn check_term_category_filter(
        definition: &QueryDefinition,
        record_ctx: &RecordContext,
    ) -> Result<Option<String>> {
        if record_ctx.name != CATEGORY_TERM_RECORD_TYPE {
            return Ok(None);
        }
        match Self::term_category_of(definition) {
            Some(category) => Ok(Some(category)),
            None => anyhow::bail!(
                "a category-term gather must filter on 'category' with a bound value, \
                 or it would list every vocabulary's terms together"
            ),
        }
    }

    /// Whether `viewer` may read the terms of vocabulary `category` (B189),
    /// by the rule the category API applies: a site-wide vocabulary reads for
    /// everyone; an owned one for someone who may read every vocabulary, a
    /// holder of the owner's declared permission, or a viewer the owner's
    /// plugin grants. A vocabulary this request cannot see (missing, or
    /// another site's) lists nothing.
    async fn term_category_readable(&self, category: &str, viewer: &UserContext) -> Result<bool> {
        let Some(vocabulary) = self.categories.get_category(category).await? else {
            return Ok(false);
        };
        if vocabulary.owner().is_none()
            || crate::content::owned_vocabulary::sees_every_vocabulary(viewer)
        {
            return Ok(true);
        }
        Ok(match self.vocabulary_view.get() {
            Some(check) => check(viewer.clone(), vocabulary).await,
            None => false,
        })
    }

    /// Rename a record gather's structural output keys to their logical names
    /// (`id`, `title`, `created`, `changed`) when the record type's physical
    /// column differs, so a row from `SELECT <table>.*` carries the same keys
    /// an Item row does, what the stock gather templates (`row.title`,
    /// `row.id`) read. Applied to the built-in `category_term` type only (its `title` is
    /// the `label` column), whole-row or an explicit field list alike, so a
    /// plugin record type keeps the physical keys its templates already read.
    fn rename_record_structural_keys(rows: &mut [serde_json::Value], record_ctx: &RecordContext) {
        for row in rows.iter_mut() {
            let Some(obj) = row.as_object_mut() else {
                continue;
            };
            for (physical, logical) in [
                (record_ctx.id_column.as_str(), "id"),
                (record_ctx.title_column.as_str(), "title"),
                (record_ctx.created_column.as_str(), "created"),
                (record_ctx.changed_column.as_str(), "changed"),
            ] {
                if physical != logical
                    && let Some(value) = obj.remove(physical)
                {
                    obj.insert(logical.to_string(), value);
                }
            }
        }
    }

    /// Log, once per process, that a gather over `record_type` named `field`,
    /// which the record type does not declare, and that it was dropped.
    ///
    /// At most [`UNDECLARED_WARNED_CAP`] pairs are remembered: a definition
    /// handed to gather directly (a plugin's `query` call) can name any field,
    /// so past the cap a drop is logged at debug level instead of being kept.
    fn warn_undeclared_once(&self, record_type: &str, field: &str) {
        let first = {
            let mut warned = self.undeclared_warned.lock();
            let key = (record_type.to_string(), field.to_string());
            if warned.contains(&key) {
                false
            } else if warned.len() < UNDECLARED_WARNED_CAP {
                warned.insert(key)
            } else {
                tracing::debug!(
                    record_type,
                    field,
                    "a gather names a field its record type does not declare; the field is dropped"
                );
                false
            }
        };
        if first {
            tracing::warn!(
                record_type,
                field,
                "a gather names a field its record type does not declare; the field is dropped"
            );
        }
    }

    /// [`Self::undeclared_record_fields`] against the record types this
    /// service has registered: the save check of the admin form and of
    /// [`Self::register_query`]. Empty before the registry is bound.
    pub fn record_field_errors(&self, definition: &QueryDefinition) -> Vec<String> {
        match self.record_types.get() {
            Some(registry) => {
                Self::undeclared_record_fields(definition, &|name| registry.get(name).cloned())
            }
            None => Vec::new(),
        }
    }

    /// Remove from `definition` and its includes every field a record gather
    /// names that its record type does not declare, as execution drops them,
    /// returning one description per field removed. For an export, which
    /// writes a stored gather as it runs.
    pub fn strip_undeclared_record_fields(
        definition: &mut QueryDefinition,
        record_type: &dyn Fn(&str) -> Option<crate::content::RecordTypeDef>,
    ) -> Vec<String> {
        let mut removed = Vec::new();
        if let Some(name) = definition.record_type.clone()
            && let Some(def) = record_type(&name)
        {
            for field in drop_undeclared_record_fields(definition, &def) {
                removed.push(format!(
                    "field '{field}' is not declared by record type '{name}'"
                ));
            }
        }
        for include in definition.includes.values_mut() {
            removed.extend(Self::strip_undeclared_record_fields(
                &mut include.definition,
                record_type,
            ));
        }
        removed
    }

    /// Errors for every field a record gather (or any of its includes) names
    /// that its record type does not declare, for the save and import checks.
    /// A definition over an unknown record type yields none here: execution
    /// refuses it.
    pub fn undeclared_record_fields(
        definition: &QueryDefinition,
        record_type: &dyn Fn(&str) -> Option<crate::content::RecordTypeDef>,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(name) = definition.record_type.as_deref()
            && let Some(def) = record_type(name)
        {
            for field in definition
                .fields
                .iter()
                .filter(|f| !reads_a_join(definition, f) && !def.declares(&f.field_name))
            {
                errors.push(format!(
                    "field '{}' is not declared by record type '{name}'",
                    field.field_name
                ));
            }
        }
        for include in definition.includes.values() {
            errors.extend(Self::undeclared_record_fields(
                &include.definition,
                record_type,
            ));
        }
        errors
    }

    /// Fetch one page of a lightweight-record gather (P11g / D-54, D-55).
    ///
    /// Record-level visibility (the declared published flag) is already an exact
    /// SQL predicate in the builder, so — unlike the Item path — there is no
    /// per-row `check_access` over-fetch loop (records have no per-row access tap
    /// in 1.0). Fetch the window, then refine **field** visibility through the
    /// same FR-8 seam Items use, keyed on the record type name.
    async fn fetch_record_page(
        &self,
        builder: &GatherQueryBuilder,
        viewer: &UserContext,
        start: u64,
        per_page: u32,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        record_ctx: &RecordContext,
    ) -> Result<(Vec<serde_json::Value>, bool)> {
        let main_sql = builder.build_window(start, u64::from(per_page.max(1)));
        // Only declared columns leave: a gather listing no fields selects the
        // whole row, which may hold columns the plugin never declared, so the
        // page is projected onto the declared ones before it becomes JSON.
        let sql = match &record_ctx.projection {
            Some(projection) => {
                format!("SELECT row_to_json(p) FROM ({projection} FROM ({main_sql}) t) p")
            }
            None => format!("SELECT row_to_json(t) FROM ({main_sql}) t"),
        };
        let mut rows: Vec<serde_json::Value> = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_all(&mut **tx)
            .await
            .context("failed to execute record query window")?;

        if let Some(items) = self.item_access.get() {
            Self::apply_record_field_filtering(items, viewer, &mut rows, record_ctx).await;
        }
        if record_ctx.name == CATEGORY_TERM_RECORD_TYPE {
            Self::rename_record_structural_keys(&mut rows, record_ctx);
        }

        // Record-level visibility is the exact SQL predicate, so a short page
        // means the source is exhausted, never an access cap.
        Ok((rows, false))
    }

    /// Field-level access for a lightweight-record page (P11g / D-55).
    ///
    /// Routes through the **same** `field_access_decisions` core the Item seam
    /// uses — one batched `tap_field_access` dispatch keyed on the record type
    /// name over the record's declared logical field names (the field-map keys,
    /// the record analog of Item dynamic fields). A denied logical field has its
    /// physical target (a top-level column or a `fields.`-rooted JSONB key)
    /// removed from every row. Deny-wins and the fail-open default are identical
    /// to Items: there is no second access path.
    async fn apply_record_field_filtering(
        items: &ItemService,
        viewer: &UserContext,
        rows: &mut [serde_json::Value],
        record_ctx: &RecordContext,
    ) {
        if rows.is_empty() || record_ctx.field_targets.is_empty() {
            return;
        }
        let logical: Vec<String> = record_ctx.field_targets.keys().cloned().collect();
        let decisions = items
            .field_access_decisions(viewer, &record_ctx.name, &logical, "view")
            .await;

        for row in rows.iter_mut() {
            remove_denied_record_fields(row, record_ctx, &decisions);
        }
    }

    /// Apply exposed filter values from user input, then **drop** any exposed
    /// filter left without one.
    ///
    /// An exposed filter is a question put to the reader, and a reader who does
    /// not answer it is asking for everything — so an unanswered exposed filter
    /// must place no constraint at all. It used to keep its *definition* value
    /// instead, which for the common `""` default made `Equals` emit
    /// `field = ''`: an empty list over an Item gather's JSONB text, and over a
    /// record type's real `uuid` column a hard `invalid input syntax for type
    /// uuid: ""` — a 500 on the page's own default state
    /// (**G-EXPOSED-FILTER-NO-MATCH-ALL**, Argus M3; M1's shipped `/articles`
    /// route was serving exactly that).
    ///
    /// `In`, `NotIn` and `FullTextSearch` already skipped empty values in the
    /// query builder, and `HasTagOrDescendants` already dropped non-UUIDs in
    /// [`Self::resolve_category_hierarchies`]; this makes the rule uniform
    /// across every operator rather than true of four of them.
    ///
    /// `IsNull` / `IsNotNull` are exempt: they are complete without a value, so
    /// "no value" is not the unanswered state for them.
    async fn resolve_exposed_filters(
        &self,
        mut definition: QueryDefinition,
        exposed_values: HashMap<String, FilterValue>,
    ) -> Result<QueryDefinition> {
        for filter in &mut definition.filters {
            if filter.exposed
                && let Some(value) = exposed_values.get(&filter.field)
            {
                filter.value = value.clone();
            }
        }

        definition.filters.retain(|filter| {
            // A ranked filter whose plugin is disabled is kept, however unset:
            // it must reach `resolve_ranked_filters` and fail there.
            let provider_missing = ranked::provider_name(filter)
                .is_some_and(|name| !self.ranked_providers.is_available(name));
            let unanswered = !provider_missing && Self::exposed_filter_is_unanswered(filter);
            if unanswered {
                tracing::debug!(
                    field = %filter.field,
                    "exposed filter left unanswered; dropping it (match-all)"
                );
            }
            !unanswered
        });

        Ok(definition)
    }

    /// Whether a filter is an exposed one the reader left unanswered, and so
    /// must place no constraint. See [`Self::resolve_exposed_filters`].
    fn exposed_filter_is_unanswered(filter: &QueryFilter) -> bool {
        filter.exposed
            // A filter naming an unregistered provider is never dropped as
            // match-all: it must reach `resolve_ranked_filters` and fail there.
            && !ranked::provider_name(filter).is_some_and(|name| !ranked::is_registered(name))
            && !matches!(
                filter.operator,
                FilterOperator::IsNull | FilterOperator::IsNotNull
            )
            && filter.value.is_unset()
    }

    /// Resolve category hierarchy filters by expanding tag IDs.
    ///
    /// Filters with a non-UUID value (e.g. exposed filters whose user has not
    /// yet provided a value, or contextual `UrlArg` filters when the argument
    /// is absent) are silently **dropped** rather than causing an error. This
    /// makes `HasTagOrDescendants` behave like other optional exposed filters:
    /// no value → no constraint → all results are returned.
    async fn resolve_category_hierarchies(
        &self,
        mut definition: QueryDefinition,
    ) -> Result<QueryDefinition> {
        let mut resolved_filters = Vec::new();

        for filter in definition.filters {
            if filter.operator == FilterOperator::HasTagOrDescendants {
                // Skip if no UUID value is present (exposed filter with no
                // user input, or UrlArg not found in context).
                let Some(tag_id) = filter.value.as_uuid() else {
                    continue;
                };

                let descendant_ids = self.categories.get_tag_with_descendants(tag_id).await?;

                // Replace with HasAnyTag using expanded list
                resolved_filters.push(QueryFilter {
                    table_alias: None,
                    field: filter.field,
                    operator: FilterOperator::HasAnyTag,
                    value: FilterValue::List(
                        descendant_ids.into_iter().map(FilterValue::Uuid).collect(),
                    ),
                    exposed: filter.exposed,
                    exposed_label: filter.exposed_label,
                    widget: Default::default(),
                });
            } else {
                resolved_filters.push(filter);
            }
        }
        definition.filters = resolved_filters;

        // A grouped filter is rewritten in place: one with no tag places no
        // constraint, which the builder already gives it.
        for filter in definition.group_filters_mut() {
            if filter.operator == FilterOperator::HasTagOrDescendants
                && let Some(tag_id) = filter.value.as_uuid()
            {
                let descendant_ids = self.categories.get_tag_with_descendants(tag_id).await?;
                filter.operator = FilterOperator::HasAnyTag;
                filter.value =
                    FilterValue::List(descendant_ids.into_iter().map(FilterValue::Uuid).collect());
            }
        }
        Ok(definition)
    }

    /// Resolve ranked candidate filters into a concrete `id IN (...)`
    /// predicate the query builder can express.
    ///
    /// Each ranked filter (`semantic_similarity`, or `ranked` naming a
    /// provider) goes to its provider, which returns item ids best first; the
    /// filter becomes `id In [ids]` and the rest of the gather composes over
    /// those candidates. Item access applies to the rows afterwards, as for any
    /// gather, so a provider can narrow a result and never widen it.
    ///
    /// The first ranked filter that produces ids sets
    /// `QueryDefinition.relevance_order`, so an unsorted gather returns rows
    /// best first. An explicit gather sort overrides it (see
    /// [`QueryDefinition::relevance_order`] and `add_sorts`).
    ///
    /// A provider that finds nothing, or cannot run, leaves the filter in
    /// place, which the query builder turns into no match. An empty `In` list
    /// would instead drop the filter and widen the result.
    ///
    /// A filter naming a provider that is not registered fails the gather for
    /// an administrator, with a message naming the plugin to enable, and lists
    /// no rows for anyone else. Neither sees an unfiltered list.
    async fn resolve_ranked_filters(
        &self,
        mut definition: QueryDefinition,
        viewer: &UserContext,
    ) -> Result<QueryDefinition> {
        // Fast path: nothing to resolve if no ranked filters are present.
        if !definition
            .filters
            .iter()
            .any(|f| ranked::provider_name(f).is_some())
        {
            return Ok(definition);
        }

        let mut resolved_filters = Vec::with_capacity(definition.filters.len());
        let mut relevance_order: Option<Vec<Uuid>> = None;
        let definition_network_wide = definition.network_wide;
        for filter in definition.filters {
            let Some(name) = ranked::provider_name(&filter) else {
                resolved_filters.push(filter);
                continue;
            };
            // A name no filter may use, or a provider whose plugin is not
            // enabled: an administrator sees which plugin to enable and
            // everyone else gets no rows, never the unfiltered list.
            let candidates = match self.ranked_providers.get(name) {
                Some(provider) => provider.candidates(&filter, definition_network_wide).await,
                None => ranked::Candidates::Unregistered,
            };
            match candidates {
                ranked::Candidates::Unregistered => {
                    if viewer.can("administer site") {
                        anyhow::bail!("{}", ranked::unregistered_message(&filter.field, name));
                    }
                    tracing::error!(provider = %name, "gather names an unregistered ranked provider");
                    resolved_filters.push(filter);
                }
                ranked::Candidates::Ranked(ids) if !ids.is_empty() => {
                    if relevance_order.is_none() {
                        relevance_order = Some(ids.clone());
                    }
                    resolved_filters.push(QueryFilter {
                        table_alias: None,
                        field: "id".to_string(),
                        operator: FilterOperator::In,
                        value: FilterValue::List(ids.into_iter().map(FilterValue::Uuid).collect()),
                        exposed: filter.exposed,
                        exposed_label: filter.exposed_label,
                        widget: Default::default(),
                    });
                }
                ranked::Candidates::Replace(replacement) => resolved_filters.push(*replacement),
                // No candidates: keep the ranked filter so the builder
                // produces FALSE (no match).
                _ => resolved_filters.push(filter),
            }
        }

        definition.filters = resolved_filters;
        definition.relevance_order = relevance_order;
        Ok(definition)
    }

    /// The messages for every filter of `definition` that names a ranked
    /// candidate provider the kernel does not register, each naming the plugin
    /// to enable. The save paths (the admin editor, a config import) refuse a
    /// definition with any; a run answers it through
    /// `resolve_ranked_filters`.
    pub fn ranked_provider_errors(definition: &QueryDefinition) -> Vec<String> {
        ranked::unregistered_provider_errors(definition)
    }

    /// Resolve custom filter extensions by calling each handler's resolve phase.
    async fn resolve_custom_filters(
        &self,
        mut definition: QueryDefinition,
    ) -> Result<QueryDefinition> {
        let mut resolved_filters = Vec::new();

        for filter in definition.filters {
            if let FilterOperator::Custom(ref name) = filter.operator {
                let name = name.clone();
                if let Some((handler, config)) = self.extensions.get_filter(&name) {
                    let resolved = handler
                        .resolve(filter, config, &self.pool)
                        .await
                        .context(format!("failed to resolve custom filter '{name}'"))?;
                    resolved_filters.push(resolved);
                } else {
                    resolved_filters.push(filter);
                }
            } else {
                resolved_filters.push(filter);
            }
        }
        definition.filters = resolved_filters;

        for filter in definition.group_filters_mut() {
            if let FilterOperator::Custom(ref name) = filter.operator
                && let Some((handler, config)) = self.extensions.get_filter(name)
            {
                let name = name.clone();
                *filter = handler
                    .resolve(filter.clone(), config, &self.pool)
                    .await
                    .context(format!("failed to resolve custom filter '{name}'"))?;
            }
        }
        Ok(definition)
    }

    /// Take out of `definition` what would let its reader steer by a field of an
    /// item or record: an exposed filter, a sort, and an include matched on one.
    /// Rows would otherwise tell its values by which are listed and in what
    /// order. Used while every field is hidden from the reader
    /// ([`crate::plugin::field_guards`]); a field a plugin denies is judged by
    /// its own decision later.
    ///
    /// `true` when a filter compares a field with an address argument the reader
    /// gave, or with a field of the item on the page: nothing may be listed,
    /// as when there is no such item.
    fn drop_field_steering(
        &self,
        definition: &mut QueryDefinition,
        context: &QueryContext,
    ) -> bool {
        let record = definition
            .record_type
            .as_deref()
            .and_then(|name| self.record_types.get()?.get(name).cloned());
        let of_field = |field: &str| {
            field == "fields"
                || field.starts_with("fields.")
                || field == "search_vector"
                || field == super::field_sql::COPY_COLUMN
                || record
                    .as_ref()
                    .is_some_and(|record| record.logical_field(field).is_some())
        };
        let reads = |filter: &QueryFilter| {
            of_field(&filter.field)
                || matches!(
                    filter.operator,
                    FilterOperator::HasTag
                        | FilterOperator::HasAnyTag
                        | FilterOperator::HasAllTags
                        | FilterOperator::HasTagOrDescendants
                        | FilterOperator::FullTextSearch
                        | FilterOperator::SemanticSimilarity
                        | FilterOperator::Ranked(_)
                        | FilterOperator::Custom(_)
                )
        };
        let given = |filter: &QueryFilter| match &filter.value {
            FilterValue::Contextual(ContextualValue::UrlArg(name)) => {
                reads(filter)
                    && context
                        .url_args
                        .get(name)
                        .is_some_and(|value| !value.trim().is_empty())
            }
            FilterValue::Contextual(ContextualValue::CurrentItemField(_)) => true,
            _ => false,
        };
        if definition
            .filters_and_conditions_mut()
            .into_iter()
            .any(|filter| given(filter))
        {
            return true;
        }
        let steers = |filter: &QueryFilter| filter.exposed && reads(filter);
        definition.filters.retain(|filter| !steers(filter));
        for group in &mut definition.filter_groups {
            group.retain(&|filter| !steers(filter));
        }
        definition.sorts.retain(|sort| !of_field(&sort.field));
        definition.includes.retain(|_, include| {
            !of_field(&include.parent_field) && !include.child_field.starts_with("fields.")
        });
        false
    }

    /// Resolve contextual values in filters, replacing `ContextualValue` variants
    /// with concrete `FilterValue`s based on the runtime context.
    ///
    /// Returns the rewritten definition and whether a filter named
    /// [`ContextualValue::CurrentItem`] or [`ContextualValue::CurrentItemField`]
    /// while `context` carries no current item (or, for a field, the item has
    /// no value for it): the caller must then treat the whole gather as
    /// unsatisfiable (B186) rather than run it with that one filter merely
    /// unconstrained.
    fn resolve_contextual_values(
        mut definition: QueryDefinition,
        context: &QueryContext,
    ) -> (QueryDefinition, bool) {
        let mut missing_current_item = false;
        for filter in definition.filters_and_conditions_mut() {
            if let FilterValue::Contextual(ref ctx_val) = filter.value {
                filter.value = match ctx_val {
                    // An anonymous viewer has no account to match, so the gather is
                    // unsatisfiable, as with no current item: it lists nothing.
                    ContextualValue::CurrentUser => match context.current_user_id {
                        Some(id) => FilterValue::Uuid(id),
                        None => {
                            missing_current_item = true;
                            FilterValue::Null(())
                        }
                    },
                    ContextualValue::CurrentTime => {
                        FilterValue::Integer(chrono::Utc::now().timestamp())
                    }
                    ContextualValue::CurrentDate => {
                        FilterValue::String(chrono::Local::now().format("%Y-%m-%d").to_string())
                    }
                    // An absent URL argument is the contextual plane's version
                    // of an unanswered exposed filter, and used to resolve to
                    // `""` — which `Equals` emitted as `field = ''`, erroring
                    // outright over a `uuid` column (G-EXPOSED-FILTER-NO-MATCH-ALL,
                    // the same defect reached from `/stories/topic` with no
                    // `?topic=`). `Null` carries no constraint for every
                    // operator, matching `HasTagOrDescendants`' documented
                    // "no value → no constraint".
                    //
                    // Deliberately *not* extended to `CurrentUser`: an anonymous
                    // viewer must keep constraining, or a reader-scoped gather would
                    // return every row.
                    ContextualValue::UrlArg(name) => context
                        .url_args
                        .get(name)
                        .filter(|v| !v.trim().is_empty())
                        .map(|v| FilterValue::String(v.clone()))
                        .unwrap_or(FilterValue::Null(())),
                    ContextualValue::CurrentItem => match context.current_item_id {
                        Some(id) => FilterValue::Uuid(id),
                        None => {
                            missing_current_item = true;
                            FilterValue::Null(())
                        }
                    },
                    ContextualValue::CurrentItemField(name) => match context.current_item_id {
                        None => {
                            missing_current_item = true;
                            FilterValue::Null(())
                        }
                        // The item carries no value here (absent, null or an
                        // empty list): nothing can match it, so the gather is
                        // as unsatisfiable as with no item at all — "related
                        // by tag" on an untagged recipe lists nothing, not
                        // every recipe.
                        Some(_) => match context
                            .current_item_fields
                            .as_ref()
                            .and_then(|fields| fields.get(name))
                            .map(filter_value_from_json)
                            .filter(|value| !value.is_unset())
                            .and_then(|value| usable_for_tag_operator(&filter.operator, value))
                        {
                            Some(value) => value,
                            None => {
                                missing_current_item = true;
                                FilterValue::Null(())
                            }
                        },
                    },
                };
            }
        }
        (definition, missing_current_item)
    }

    /// Execute batched include sub-queries and distribute results into parent items.
    ///
    /// The parents are the rows a gather gave, the item of each (none for rows that
    /// are no items) and the builder it was read with, which says what of a row reads
    /// as empty ([`GatherQueryBuilder::row_reads_empty`]). The rows of an include are
    /// chosen by its child field in a statement, which has that rule.
    ///
    /// `depth` tracks recursion level; includes within includes are supported up to
    /// `MAX_INCLUDE_DEPTH` levels. Child contextual values are resolved per-include.
    fn execute_includes<'a>(
        &'a self,
        (parent_items, row_items, builder): (
            &'a mut [serde_json::Value],
            &'a [access::RowItem],
            &'a GatherQueryBuilder,
        ),
        includes: &'a HashMap<String, super::types::IncludeDefinition>,
        stage_ids: &'a [Uuid],
        context: &'a QueryContext,
        depth: u8,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if depth >= MAX_INCLUDE_DEPTH {
                tracing::warn!(
                    depth,
                    "include depth limit ({}) reached, skipping nested includes",
                    MAX_INCLUDE_DEPTH
                );
                return Ok(());
            }

            for (include_name, include_def) in includes {
                // 1. Collect and deduplicate parent binding values
                let path = include_def.parent_field.as_str();
                let parents: Vec<Option<String>> = parent_items
                    .iter()
                    .enumerate()
                    .map(|(at, row)| {
                        let empty = row_items
                            .get(at)
                            .is_some_and(|item| builder.row_reads_empty(row, item, path));
                        if empty {
                            None
                        } else {
                            extract_field_value(row, path)
                        }
                    })
                    .collect();
                let mut seen = HashSet::new();
                let parent_values: Vec<String> = parents
                    .iter()
                    .flatten()
                    .filter(|v| seen.insert((*v).clone()))
                    .cloned()
                    .collect();

                if parent_values.is_empty() {
                    // No parents to match — embed empty arrays/nulls
                    for item in parent_items.iter_mut() {
                        if let Some(obj) = item.as_object_mut() {
                            if include_def.singular {
                                obj.insert(include_name.clone(), serde_json::Value::Null);
                            } else {
                                obj.insert(include_name.clone(), serde_json::json!([]));
                            }
                        }
                    }
                    continue;
                }

                // 2. Build child query with In filter for batch loading
                let mut child_def = include_def.definition.clone();

                // Convert parent values to FilterValue list
                let filter_values: Vec<FilterValue> = parent_values
                    .iter()
                    .map(|v| {
                        if let Ok(uuid) = Uuid::parse_str(v) {
                            FilterValue::Uuid(uuid)
                        } else {
                            FilterValue::String(v.clone())
                        }
                    })
                    .collect();

                child_def.filters.push(QueryFilter {
                    table_alias: None,
                    field: include_def.child_field.clone(),
                    operator: FilterOperator::In,
                    value: FilterValue::List(filter_values),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                });

                // Resolve contextual values in child definition. A filter naming
                // the current item when the page shows none (B186) makes this
                // include unsatisfiable, the same as finding no parent values
                // above: embed empty results rather than run a query whose
                // now-Null filter would no longer carry that constraint.
                let (child_def, missing_current_item) =
                    Self::resolve_contextual_values(child_def, context);
                if missing_current_item {
                    for item in parent_items.iter_mut() {
                        if let Some(obj) = item.as_object_mut() {
                            if include_def.singular {
                                obj.insert(include_name.clone(), serde_json::Value::Null);
                            } else {
                                obj.insert(include_name.clone(), serde_json::json!([]));
                            }
                        }
                    }
                    continue;
                }

                // Default limit for child queries; warn if results may be truncated
                let default_child_limit: u32 = 1000;
                let child_display = include_def.display.clone().unwrap_or(QueryDisplay {
                    items_per_page: Some(default_child_limit),
                    ..Default::default()
                });

                // 3. Execute child query (single batched query), and its own includes
                let child_result = self
                    .run_definition(
                        &child_def,
                        &child_display,
                        1,
                        HashMap::new(),
                        stage_ids,
                        context,
                        &RunScope {
                            depth: depth + 1,
                            ..RunScope::SITE
                        },
                    )
                    .await
                    .context(format!("failed to execute include '{include_name}'"))?;

                if child_result.total > child_result.items.len() as u64 {
                    tracing::warn!(
                        include = %include_name,
                        returned = child_result.items.len(),
                        total = child_result.total,
                        "include results truncated; consider adding a display limit to the include definition"
                    );
                }

                // 4. Distribute child results into parent items
                let child_items: Vec<serde_json::Value> = child_result.items;

                for (item, parent_val) in parent_items.iter_mut().zip(parents) {
                    let matching: Vec<&serde_json::Value> = child_items
                        .iter()
                        .filter(|child| {
                            let child_val = extract_field_value(child, &include_def.child_field);
                            parent_val.is_some() && child_val == parent_val
                        })
                        .collect();

                    if let Some(obj) = item.as_object_mut() {
                        if include_def.singular {
                            obj.insert(
                                include_name.clone(),
                                matching
                                    .first()
                                    .map(|v| (*v).clone())
                                    .unwrap_or(serde_json::Value::Null),
                            );
                        } else {
                            obj.insert(
                                include_name.clone(),
                                serde_json::Value::Array(matching.into_iter().cloned().collect()),
                            );
                        }
                    }
                }
            }

            Ok(())
        })
    }

    /// Clone a query with a new ID. The clone has none of the source's addresses
    /// (its canonical URL, its routes and its feeds), which the source keeps: a
    /// site's own gather is served before a shipped one, so a clone that had them
    /// would take the page. It answers at `/gather/{new_id}`.
    pub async fn clone_query(&self, source_id: &str, new_id: &str) -> Result<GatherQuery> {
        let source = self
            .get_query(source_id)
            .ok_or_else(|| anyhow::anyhow!("query not found: {source_id}"))?
            .clone();

        let cloned = GatherQuery {
            query_id: new_id.to_string(),
            label: format!("{} (copy)", source.label),
            description: source.description.clone(),
            definition: source.definition.clone(),
            display: QueryDisplay {
                canonical_url: None,
                routes: Vec::new(),
                feed: None,
                ..source.display.clone()
            },
            plugin: crate::plugin::names::ADMIN.to_string(),
            created: 0, // will be set by register_query
            changed: 0,
        };

        self.register_query(cloned.clone()).await?;
        Ok(cloned)
    }

    /// Delete the request's site's own gather `query_id`: whether it had one. Where
    /// it was a copy of a catalogue gather, the site is served that again
    /// ([`Self::restore_query`] also settles the addresses). A catalogue gather the
    /// site has not changed is not its to delete.
    pub async fn delete_query(&self, query_id: &str) -> Result<bool> {
        // Held from the write to the cache update; see `writes`.
        let _write = self.writes.lock().await;
        let site = crate::tenant_scope::write_tenant();
        if !store::delete_own(&self.pool, site, query_id).await? {
            return Ok(false);
        }
        self.registry.write().remove_own(site, query_id);
        self.site_changed(site);
        Ok(true)
    }

    /// Put the request's site's copy of the catalogue gather `query_id` back as
    /// shipped: the copy goes, and the redirect from `/gather/{id}` to the
    /// copy's own address with it. What is served now; `None` when there is
    /// nothing to put back.
    ///
    /// # Errors
    ///
    /// When a statement fails, or a gather of the site has an address of the
    /// shipped one ([`AddressTaken`]).
    pub async fn restore_query(&self, query_id: &str) -> Result<Option<GatherQuery>> {
        let site = crate::tenant_scope::write_tenant();
        let Some((own, shipped)) = self.copy_and_shipped(query_id) else {
            return Ok(None);
        };
        if let Some(taken) = self.address_taken(site, &shipped) {
            return Err(taken.into());
        }
        if !self.delete_query(query_id).await? {
            return Ok(None);
        }
        if own.display.canonical_url != shipped.display.canonical_url
            && let Some(address) = &own.display.canonical_url
        {
            // The one this service added. Without the redirects plugin there is
            // no table, and nothing to take away.
            let gone = sqlx::query(
                "DELETE FROM redirect WHERE source = $1 AND destination = $2 \
                   AND language = 'en' AND tenant_id = $3",
            )
            .bind(format!("/gather/{query_id}"))
            .bind(address)
            .bind(site)
            .execute(&self.pool)
            .await;
            match gone {
                Ok(_) => bump(CacheKind::Redirects),
                Err(e) => tracing::debug!(error = %e, query_id, "no redirect taken away"),
            }
        }
        Ok(Some(shipped))
    }

    /// The request's site's copy of the catalogue gather `query_id`, and that
    /// gather; `None` when the site has not changed it.
    pub fn copy_and_shipped(&self, query_id: &str) -> Option<(GatherQuery, GatherQuery)> {
        let registry = self.registry.read();
        let own = registry.own(crate::tenant_scope::write_tenant(), query_id)?;
        Some((own.query.clone(), registry.shipped(query_id)?.clone()))
    }

    /// The address of `query` that another gather `site` is served has, if any.
    pub fn address_taken(&self, site: Uuid, query: &GatherQuery) -> Option<AddressTaken> {
        let registry = self.registry.read();
        registry
            .of(site)
            .filter(|other| other.query_id != query.query_id)
            .find_map(|other| AddressTaken::between(query, other))
    }

    /// Store the kernel's stock gathers in the catalogue.
    ///
    /// These provide standard queries that can replace hardcoded SQL
    /// throughout the admin interface and front-end.
    pub async fn register_default_views(&self) -> Result<()> {
        for query in Self::default_views() {
            // One that is there stays as it is: the first start of an upgrade
            // has yet to ask whether somebody changed it.
            if self.shipped_query(&query.query_id).is_none() {
                self.ship_query(query).await?;
            }
        }
        Ok(())
    }

    /// Store `query` in the catalogue, as a plugin's migration does, and serve it
    /// here at once.
    ///
    /// # Errors
    ///
    /// When it cannot be stored.
    pub async fn ship_query(&self, mut query: GatherQuery) -> Result<()> {
        let _write = self.writes.lock().await;
        store::ship(&self.pool, &query).await?;
        if let Some(stored) = store::find_shipped(&self.pool, &query.query_id).await? {
            query = stored;
        }
        self.registry.write().put_shipped(query);
        self.changed();
        bump(CacheKind::Gather);
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        Ok(())
    }

    /// The stock views [`Self::register_default_views`] registers.
    pub fn default_views() -> Vec<GatherQuery> {
        use super::types::{DisplayFormat, PagerConfig, PagerStyle, QuerySort, SortDirection};

        vec![
            // ── 23.7: Core Content Gather Views ──
            GatherQuery {
                query_id: "core.published_items".to_string(),
                label: "Published items".to_string(),
                description: Some("All published content items".to_string()),
                definition: QueryDefinition {
                    base_table: "item".to_string(),
                    filters: vec![QueryFilter {
                        table_alias: None,
                        field: "status".to_string(),
                        operator: FilterOperator::Equals,
                        value: FilterValue::Integer(1),
                        exposed: false,
                        exposed_label: None,
                        widget: Default::default(),
                    }],
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "created".to_string(),
                        direction: SortDirection::Desc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(25),
                    pager: PagerConfig {
                        enabled: true,
                        style: PagerStyle::Full,
                        show_count: true,
                        zero_based: false,
                    },
                    empty_text: Some("No published content.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            GatherQuery {
                query_id: "core.items_by_type".to_string(),
                label: "Items by type".to_string(),
                description: Some("Published items filtered by content type".to_string()),
                definition: QueryDefinition {
                    base_table: "item".to_string(),
                    filters: vec![
                        QueryFilter {
                            table_alias: None,
                            field: "status".to_string(),
                            operator: FilterOperator::Equals,
                            value: FilterValue::Integer(1),
                            exposed: false,
                            exposed_label: None,
                            widget: Default::default(),
                        },
                        QueryFilter {
                            table_alias: None,
                            field: "type".to_string(),
                            operator: FilterOperator::Equals,
                            value: FilterValue::String(String::new()),
                            exposed: true,
                            exposed_label: Some("Content type".to_string()),
                            widget: Default::default(),
                        },
                    ],
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "created".to_string(),
                        direction: SortDirection::Desc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(25),
                    pager: PagerConfig {
                        enabled: true,
                        style: PagerStyle::Full,
                        show_count: true,
                        zero_based: false,
                    },
                    empty_text: Some("No items of this type.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            GatherQuery {
                query_id: "core.items_by_author".to_string(),
                label: "Items by author".to_string(),
                description: Some("Published items by a specific author".to_string()),
                definition: QueryDefinition {
                    base_table: "item".to_string(),
                    filters: vec![
                        QueryFilter {
                            table_alias: None,
                            field: "status".to_string(),
                            operator: FilterOperator::Equals,
                            value: FilterValue::Integer(1),
                            exposed: false,
                            exposed_label: None,
                            widget: Default::default(),
                        },
                        QueryFilter {
                            table_alias: None,
                            field: "author_id".to_string(),
                            operator: FilterOperator::Equals,
                            value: FilterValue::Contextual(ContextualValue::CurrentUser),
                            exposed: false,
                            exposed_label: None,
                            widget: Default::default(),
                        },
                    ],
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "created".to_string(),
                        direction: SortDirection::Desc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(25),
                    empty_text: Some("No items by this author.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            GatherQuery {
                query_id: "core.all_items".to_string(),
                label: "All items".to_string(),
                description: Some("All content items (any status)".to_string()),
                definition: QueryDefinition {
                    base_table: "item".to_string(),
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "changed".to_string(),
                        direction: SortDirection::Desc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(50),
                    pager: PagerConfig {
                        enabled: true,
                        style: PagerStyle::Full,
                        show_count: true,
                        zero_based: false,
                    },
                    empty_text: Some("No content items.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            // ── 23.8: Admin Entity Gather Views ──
            GatherQuery {
                query_id: "core.comment_list".to_string(),
                label: "Comments".to_string(),
                description: Some("All comments".to_string()),
                definition: QueryDefinition {
                    base_table: "comment".to_string(),
                    stage_aware: false,
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "created".to_string(),
                        direction: SortDirection::Desc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(50),
                    empty_text: Some("No comments.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            GatherQuery {
                query_id: "core.url_aliases".to_string(),
                label: "URL aliases".to_string(),
                description: Some("All URL aliases".to_string()),
                definition: QueryDefinition {
                    base_table: "url_alias".to_string(),
                    stage_aware: false,
                    filters: vec![QueryFilter {
                        table_alias: None,
                        field: "alias".to_string(),
                        operator: FilterOperator::Contains,
                        value: FilterValue::String(String::new()),
                        exposed: true,
                        exposed_label: Some("Path".to_string()),
                        widget: Default::default(),
                    }],
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "alias".to_string(),
                        direction: SortDirection::Asc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(50),
                    empty_text: Some("No URL aliases.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            GatherQuery {
                query_id: "core.roles".to_string(),
                label: "Roles".to_string(),
                description: Some("All user roles".to_string()),
                definition: QueryDefinition {
                    base_table: "role".to_string(),
                    stage_aware: false,
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "weight".to_string(),
                        direction: SortDirection::Asc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(50),
                    empty_text: Some("No roles defined.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
            GatherQuery {
                query_id: "core.content_types".to_string(),
                label: "Content types".to_string(),
                description: Some("All content type definitions".to_string()),
                definition: QueryDefinition {
                    base_table: "content_type".to_string(),
                    stage_aware: false,
                    sorts: vec![QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "label".to_string(),
                        direction: SortDirection::Asc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: QueryDisplay {
                    format: DisplayFormat::Table,
                    items_per_page: Some(50),
                    empty_text: Some("No content types defined.".to_string()),
                    ..Default::default()
                },
                plugin: crate::plugin::names::CORE.to_string(),
                ..Default::default()
            },
        ]
    }

    /// Why `display`'s feed cannot be saved as gather `query_id`: each feed path
    /// whose RSS path, or derived Atom path, the feed of another gather of
    /// `beside` already declares or derives. `beside` is what one site is served
    /// ([`super::GatherAudiences::of`]): two sites may each declare one feed path.
    ///
    /// The one check the admin form and `trovato config import` both run before
    /// a gather is written, so a second feed on a taken path is refused when it
    /// is saved rather than skipped at the next start
    /// ([`crate::routes::feed::plan_feeds`]). Paths of one gather that derive
    /// the same Atom path share it and are accepted. A gather with no feed
    /// returns at once.
    pub fn feed_path_refusals<'a>(
        query_id: &str,
        display: &QueryDisplay,
        beside: impl IntoIterator<Item = &'a GatherQuery>,
    ) -> Vec<String> {
        if display.feed.is_none() {
            return Vec::new();
        }
        crate::routes::feed::feed_path_collisions(query_id, display, beside)
            .iter()
            .map(crate::routes::feed::FeedPathCollision::message)
            .collect()
    }

    /// Validate a query definition for safety and correctness.
    ///
    /// Returns a list of validation errors. Empty list means valid.
    pub fn validate_definition(definition: &QueryDefinition) -> Vec<String> {
        Self::validate_definition_with(definition, &[])
    }

    /// [`Self::validate_definition`], with `own_tables` also allowed as a
    /// relationship target: the tables of the plugin that submitted the
    /// definition, already checked against its allowlist by the `query` host.
    pub fn validate_definition_with(
        definition: &QueryDefinition,
        own_tables: &[String],
    ) -> Vec<String> {
        let mut errors = Vec::new();

        // Relationship counts, per mode (`Self::validate_relationships`).

        // Base table must be non-empty
        if definition.base_table.is_empty() {
            errors.push("Base table is required".to_string());
        }

        // Validate base table name (ASCII alphanumeric + underscore, must start
        // with letter or underscore, max 63 chars — matching is_safe_identifier)
        if !is_safe_table_name(&definition.base_table) {
            errors.push("Base table name contains invalid characters".to_string());
        }

        // Which tables a definition may read. This is the one function every
        // execution path calls, so the policy holds for definitions that never
        // passed a save-time check (plugin migrations and config imports write
        // `gather_query` directly). Whether the base table is `item` or a
        // registered record's table needs the record registry, so that half is
        // `GatherService::check_base_table`.
        if is_denied_gather_table(&definition.base_table) {
            errors.push(format!(
                "Base table '{}' may not be read by a gather",
                definition.base_table
            ));
        }

        errors.extend(Self::validate_relationships(definition, own_tables));

        // A kind name has the shape of a registered one; that the row exists
        // is checked where the definition is saved (`register_query`), which
        // can reach the registry.
        for kind in &definition.kinds {
            if !crate::content::kind::is_kind_name(kind) {
                errors.push(format!("Kind '{kind}' is not a valid item kind name"));
            }
        }

        // Validate select field names and table aliases
        for field in &definition.fields {
            if !is_valid_field_name(&field.field_name) {
                errors.push(format!(
                    "Select field '{}' contains invalid characters",
                    field.field_name
                ));
            } else if is_secret_column(&field.field_name) {
                errors.push(format!(
                    "Select field '{}' may not be read by a gather",
                    field.field_name
                ));
            }
            if let Some(ref alias) = field.table_alias
                && !is_safe_table_name(alias)
            {
                errors.push(format!(
                    "Select field table alias '{alias}' contains invalid characters"
                ));
            }
        }

        // The words of a translation are parts of fields, each with its own
        // access decision: a gather names one of them, never all at once.
        let named = definition.fields.iter().map(|f| &f.field_name);
        let named = named.chain(definition.all_filters().into_iter().map(|f| &f.field));
        for name in named.chain(definition.sorts.iter().map(|s| &s.field)) {
            if access::names_all_words(name) {
                errors.push(format!(
                    "Field '{name}' is the translated words of every field: name the field \
                     too, as in '{name}.<field>.title'"
                ));
            }
        }

        // The columns the kernel adds to an item gather's rows for the access
        // check are named under one prefix, which no key of the row may take.
        if definition.base_table == "item" && definition.record_type.is_none() {
            let keys = definition
                .fields
                .iter()
                .map(super::types::QueryField::result_key);
            for key in keys.chain(definition.includes.keys().map(String::as_str)) {
                if key.starts_with(access::RESERVED_PREFIX) {
                    errors.push(format!(
                        "Output key '{key}' may not start with '{}': the prefix is the kernel's",
                        access::RESERVED_PREFIX
                    ));
                }
            }
        }

        // Validate filter field names, grouped ones too
        for filter in definition.all_filters() {
            if !is_valid_field_name(&filter.field) {
                errors.push(format!(
                    "Filter field '{}' contains invalid characters",
                    filter.field
                ));
            } else if is_secret_column(&filter.field) {
                errors.push(format!(
                    "Filter field '{}' may not be read by a gather",
                    filter.field
                ));
            }
        }

        // A group is not a form: an exposed filter or a semantic search is
        // resolved for the top level only.
        if definition.group_depth() > MAX_GROUP_DEPTH {
            errors.push(format!(
                "Filter groups nest {} deep (maximum {MAX_GROUP_DEPTH})",
                definition.group_depth()
            ));
        }
        for filter in definition.group_filters() {
            if filter.exposed {
                errors.push(format!(
                    "Filter '{}' in a filter group cannot be exposed",
                    filter.field
                ));
            }
            if filter.operator == FilterOperator::SemanticSimilarity {
                errors.push(format!(
                    "Filter '{}' in a filter group cannot be semantic_similarity",
                    filter.field
                ));
            } else if ranked::provider_name(filter).is_some() {
                errors.push(format!(
                    "Filter '{}' in a filter group cannot be a ranked candidate filter",
                    filter.field
                ));
            }
        }

        // A category-term gather (B185) reads `category_tag`, which holds
        // every vocabulary's terms in one shared table. Refuse to save one with
        // no bound `category` filter at all; `check_term_category_filter`
        // enforces the full rule (including an exposed filter left
        // unanswered) on every execution, since save-time validation alone
        // cannot see that a reader left a form field blank.
        if definition.record_type.as_deref() == Some(CATEGORY_TERM_RECORD_TYPE)
            && !definition
                .filters
                .iter()
                .any(|f| Self::bound_category(f, "category").is_some())
        {
            errors.push(
                "a category-term gather ('record_type': \"category_term\") must declare a \
                 bound 'category' filter (operator equals), or it would list every \
                 vocabulary's terms together"
                    .to_string(),
            );
        }

        errors.extend(Self::validate_aggregation(definition));

        // Validate sort field names
        for sort in &definition.sorts {
            if !is_valid_field_name(&sort.field) {
                errors.push(format!(
                    "Sort field '{}' contains invalid characters",
                    sort.field
                ));
            } else if is_secret_column(&sort.field) {
                errors.push(format!(
                    "Sort field '{}' may not be read by a gather",
                    sort.field
                ));
            }
            // "As listed" orders by the id filter's values: it needs one.
            if sort.as_listed {
                if sort.field != "id" || sort.table_alias.is_some() {
                    errors.push(format!(
                        "Sort '{}' is \"in the order listed\", which orders by id only",
                        sort.field
                    ));
                } else if !definition.has_listed_ids() {
                    errors.push(
                        "\"In the order listed\" needs a filter on id with the operator \"in\" \
                         to list the items in order"
                            .to_string(),
                    );
                }
            }
        }

        // An include runs as a gather of its own, so a stored definition is
        // only valid if every include is. Checking here refuses the whole
        // definition when it is saved, not just the include when it runs.
        let mut include_names: Vec<&String> = definition.includes.keys().collect();
        include_names.sort();
        for name in include_names {
            for error in Self::validate_definition(&definition.includes[name].definition) {
                errors.push(format!("Include '{name}': {error}"));
            }
        }

        errors
    }

    /// The rules for relationships, and for every filter, sort and select
    /// field that reads one: tables, aliases, modes, columns and limits.
    /// Each message names the offending relationship.
    fn validate_relationships(definition: &QueryDefinition, own_tables: &[String]) -> Vec<String> {
        use super::types::RelationshipMode;
        // Joins are capped as before; semi joins are cheap and capped apart.
        const MAX_JOIN_DEPTH: usize = 3;
        const MAX_EXISTS_RELATIONSHIPS: usize = 8;
        const MAX_EXISTS_NESTING: usize = 3;

        let mut errors = Vec::new();
        let rels = &definition.relationships;
        let joins = rels
            .iter()
            .filter(|r| r.mode == RelationshipMode::Join)
            .count();
        let exists = rels.len() - joins;
        if joins > MAX_JOIN_DEPTH {
            errors.push(format!(
                "Too many relationships: {joins} (maximum {MAX_JOIN_DEPTH})"
            ));
        }
        if exists > MAX_EXISTS_RELATIONSHIPS {
            errors.push(format!(
                "Too many exists relationships: {exists} (maximum {MAX_EXISTS_RELATIONSHIPS})"
            ));
        }
        // An oversized definition is refused as it is; checking each of its
        // relationships further would only repeat work on a rejected input.
        if !errors.is_empty() {
            return errors;
        }

        let find = |name: &str| rels.iter().position(|r| r.name == name);
        let simple_operator = |op: &FilterOperator| op.is_column_comparison();

        for (index, rel) in rels.iter().enumerate() {
            let who = format!("Relationship '{}'", rel.name);
            if !is_safe_table_name(&rel.target_table) {
                errors.push(format!(
                    "Relationship target table '{}' contains invalid characters",
                    rel.target_table
                ));
            } else if is_denied_gather_table(&rel.target_table)
                || !(super::joinable::is_joinable_table(&rel.target_table)
                    || own_tables.contains(&rel.target_table))
            {
                errors.push(format!(
                    "Relationship target table '{}' may not be joined by a gather",
                    rel.target_table
                ));
            }
            if !is_safe_table_name(&rel.name) {
                errors.push(format!(
                    "Relationship alias '{}' contains invalid characters",
                    rel.name
                ));
            } else if rel.name == definition.base_table || find(&rel.name) != Some(index) {
                errors.push(format!("{who}: the alias is already used"));
            }
            if !is_valid_field_name(&rel.local_field) {
                errors.push(format!(
                    "Relationship local field '{}' contains invalid characters",
                    rel.local_field
                ));
            }
            if !is_valid_field_name(&rel.foreign_field) {
                errors.push(format!(
                    "Relationship foreign field '{}' contains invalid characters",
                    rel.foreign_field
                ));
            }

            // Where local_field lives.
            if let Some(local) = rel.local_table.as_deref()
                && local != definition.base_table
            {
                match find(local) {
                    None => errors.push(format!(
                        "{who}: local_table '{local}' is not the base table or a relationship"
                    )),
                    Some(i) if i == index => {
                        errors.push(format!("{who}: local_table cannot be itself"));
                    }
                    Some(i) => {
                        let local_exists = rels[i].mode == RelationshipMode::Exists;
                        if rel.mode == RelationshipMode::Join && (local_exists || i > index) {
                            errors.push(format!(
                                "{who}: a join can only start from the base table or an \
                                 earlier join, not '{local}'"
                            ));
                        }
                    }
                }
            }

            // Nesting depth (and cycles) of an exists chain.
            if rel.mode == RelationshipMode::Exists {
                let mut depth = 1;
                let mut at = rel;
                while let Some(local) = at.local_table.as_deref() {
                    match find(local) {
                        Some(i) if rels[i].mode == RelationshipMode::Exists => {
                            depth += 1;
                            at = &rels[i];
                            if depth > MAX_EXISTS_NESTING + 1 {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                if depth > MAX_EXISTS_NESTING {
                    errors.push(format!(
                        "{who}: exists relationships nest too deep (maximum {MAX_EXISTS_NESTING})"
                    ));
                }
            }

            let registered = super::joinable::joinable_table(&rel.target_table);
            if let Some(table) = &registered {
                // A right join keeps every right hand row, so a row scope in ON
                // would not hide another viewer's rows.
                if rel.join_type == crate::gather::types::JoinType::Right
                    && rel.mode == RelationshipMode::Join
                    && table.row_scope.is_some()
                {
                    errors.push(format!(
                        "{who}: a right join to the scoped table '{}' could expose rows \
                         outside its scope; use an inner or left join",
                        rel.target_table
                    ));
                }
                if !table.allows_column(&rel.foreign_field) {
                    errors.push(format!(
                        "{who}: column '{}' of '{}' may not be read by a gather",
                        rel.foreign_field, rel.target_table
                    ));
                }
                // A join to a table with unique keys must bind one fully, so
                // it cannot multiply rows.
                if rel.mode == RelationshipMode::Join && !table.unique_keys.is_empty() {
                    let bound = |column: &String| {
                        *column == rel.foreign_field
                            || rel.conditions.iter().any(|c| {
                                c.field == *column
                                    && c.table_alias.is_none()
                                    && c.operator == FilterOperator::Equals
                                    && !matches!(
                                        c.value,
                                        FilterValue::Null(()) | FilterValue::List(_)
                                    )
                            })
                    };
                    if !table.unique_keys.iter().any(|key| key.iter().all(bound)) {
                        errors.push(format!(
                            "{who}: a join to '{}' must bind one of its unique keys {:?} \
                             (foreign_field plus equality conditions), or it can multiply rows",
                            rel.target_table, table.unique_keys
                        ));
                    }
                }
            }
            if let Some(local) = rel.local_table.as_deref()
                && let Some(i) = find(local)
                && let Some(table) = super::joinable::joinable_table(&rels[i].target_table)
                && !table.allows_column(&rel.local_field)
            {
                errors.push(format!(
                    "{who}: column '{}' of '{}' may not be read by a gather",
                    rel.local_field, rels[i].target_table
                ));
            }

            for cond in &rel.conditions {
                if !is_valid_field_name(&cond.field) {
                    errors.push(format!(
                        "{who}: condition field '{}' contains invalid characters",
                        cond.field
                    ));
                    continue;
                }
                if is_secret_column(&cond.field) {
                    errors.push(format!(
                        "{who}: condition field '{}' may not be read by a gather",
                        cond.field
                    ));
                }
                if !simple_operator(&cond.operator) {
                    errors.push(format!(
                        "{who}: condition on '{}' uses an operator conditions do not support",
                        cond.field
                    ));
                }
                if cond.exposed {
                    errors.push(format!(
                        "{who}: condition on '{}' cannot be exposed",
                        cond.field
                    ));
                }
                if cond.table_alias.is_some() {
                    errors.push(format!(
                        "{who}: a condition reads the relationship's own table, so it \
                         cannot set table_alias"
                    ));
                }
                if let Some(table) = &registered
                    && !table.allows_column(&cond.field)
                {
                    errors.push(format!(
                        "{who}: column '{}' of '{}' may not be read by a gather",
                        cond.field, rel.target_table
                    ));
                }
            }
        }

        // The alias a filter, sort or select field reads, checked.
        let alias_ok = |alias: &str, column: &str, what: &str, errors: &mut Vec<String>| {
            let Some(i) = find(alias) else {
                errors.push(format!("{what} names unknown relationship '{alias}'"));
                return;
            };
            if rels[i].mode != RelationshipMode::Join {
                errors.push(format!(
                    "Relationship '{alias}': an exists relationship is only a predicate, \
                     so {what} cannot read it"
                ));
            }
            if let Some(table) = super::joinable::joinable_table(&rels[i].target_table)
                && !table.allows_column(column)
            {
                errors.push(format!(
                    "Relationship '{alias}': column '{column}' of '{}' may not be read by a gather",
                    rels[i].target_table
                ));
            }
        };
        for filter in definition.all_filters() {
            match filter.operator {
                FilterOperator::Exists | FilterOperator::NotExists => {
                    match find(&filter.field) {
                        Some(i) if rels[i].mode == RelationshipMode::Exists => {
                            if rels[i].local_table.as_deref().is_some_and(|l| {
                                find(l).is_some_and(|j| rels[j].mode == RelationshipMode::Exists)
                            }) {
                                errors.push(format!(
                                    "Relationship '{}': a nested exists relationship applies \
                                     inside its parent and cannot be filtered on its own",
                                    filter.field
                                ));
                            }
                        }
                        _ => errors.push(format!(
                            "Filter '{}' with operator exists must name a relationship in \
                             exists mode",
                            filter.field
                        )),
                    }
                    if filter.table_alias.is_some() {
                        errors.push(format!(
                            "Filter '{}' with operator exists cannot set table_alias",
                            filter.field
                        ));
                    }
                }
                _ => {
                    if let Some(alias) = filter.table_alias.as_deref() {
                        alias_ok(
                            alias,
                            &filter.field,
                            &format!("a filter on '{}'", filter.field),
                            &mut errors,
                        );
                        if !simple_operator(&filter.operator) {
                            errors.push(format!(
                                "Filter '{}' on relationship '{alias}' uses an operator a \
                                 related table does not support",
                                filter.field
                            ));
                        }
                    }
                }
            }
        }
        for sort in &definition.sorts {
            if let Some(alias) = sort.table_alias.as_deref() {
                alias_ok(
                    alias,
                    &sort.field,
                    &format!("a sort on '{}'", sort.field),
                    &mut errors,
                );
            }
        }
        for field in &definition.fields {
            if let Some(alias) = field.table_alias.as_deref()
                && find(alias).is_some()
            {
                alias_ok(
                    alias,
                    &field.field_name,
                    &format!("select field '{}'", field.field_name),
                    &mut errors,
                );
            }
        }
        errors
    }

    /// The rules for `group_by`, `aggregates`, `having` and `distinct`.
    ///
    /// Content is refused (see [`Aggregation`](super::types::Aggregation)). Every column named is a plain
    /// base-table column; a grouped definition projects its `group_by` columns
    /// and aggregate labels only, so it sets no `fields` and sorts by those.
    fn validate_aggregation(definition: &QueryDefinition) -> Vec<String> {
        let agg = &definition.aggregation;
        let mut errors = Vec::new();
        if !agg.is_set() {
            return errors;
        }
        if definition.base_table == "item" || definition.record_type.is_some() {
            errors.push(
                "group_by, aggregates, having and distinct are not available on content: \
                 an aggregate would count rows the viewer may not see"
                    .to_string(),
            );
            return errors;
        }
        let plain_column = |name: &str| is_safe_table_name(name) && !is_secret_column(name);
        for column in &agg.group_by {
            if !plain_column(column) {
                errors.push(format!("group_by column '{column}' is not a plain column"));
            }
        }
        for (i, aggregate) in agg.aggregates.iter().enumerate() {
            if !is_safe_table_name(&aggregate.label) {
                errors.push(format!(
                    "Aggregate label '{}' contains invalid characters",
                    aggregate.label
                ));
            }
            if agg.group_by.contains(&aggregate.label)
                || agg.aggregates[..i]
                    .iter()
                    .any(|a| a.label == aggregate.label)
            {
                errors.push(format!(
                    "Aggregate label '{}' is used twice",
                    aggregate.label
                ));
            }
            match aggregate.field.as_deref() {
                None if aggregate.function != AggregateFunction::Count => {
                    errors.push(format!("Aggregate '{}' needs a field", aggregate.label));
                }
                Some(column) if !plain_column(column) => {
                    errors.push(format!("Aggregate field '{column}' is not a plain column"));
                }
                _ => {}
            }
        }
        for condition in &agg.having {
            if agg.aggregate(&condition.field).is_none() {
                errors.push(format!(
                    "having names '{}', which is not an aggregate label",
                    condition.field
                ));
            }
            let comparison = matches!(
                condition.operator,
                FilterOperator::Equals
                    | FilterOperator::NotEquals
                    | FilterOperator::GreaterThan
                    | FilterOperator::LessThan
                    | FilterOperator::GreaterOrEqual
                    | FilterOperator::LessOrEqual
            );
            let number = matches!(
                condition.value,
                FilterValue::Integer(_) | FilterValue::Float(_)
            );
            if !comparison || !number {
                errors.push(format!(
                    "having on '{}' must compare it with a number",
                    condition.field
                ));
            }
        }
        if agg.is_grouped() {
            if !definition.fields.is_empty() {
                errors.push(
                    "A grouped definition returns its group_by columns and aggregates; \
                     it sets no fields"
                        .to_string(),
                );
            }
            for sort in &definition.sorts {
                if !agg.group_by.contains(&sort.field) && agg.aggregate(&sort.field).is_none() {
                    errors.push(format!(
                        "Sort '{}' is neither a group_by column nor an aggregate label",
                        sort.field
                    ));
                }
            }
        }
        errors
    }

    /// Refuse a base table that is neither `item` nor a registered
    /// lightweight-record type's table.
    ///
    /// A record gather names its type rather than its table (the table is
    /// filled in from the registry by `resolve_record_context`), so the type is
    /// what is checked. Anything else must be an item gather. Before this rule,
    /// a non-item base table produced no rows only by accident: the item access
    /// pass drops a row without a `type` column, which says nothing about a
    /// table that happens to have one.
    ///
    /// A [`GatherEntityTable`](super::types::GatherEntityTable) is the third
    /// kind (B331), returned when it is the base: read only by a `viewer`
    /// holding its permission, and never joined to `item` or
    /// `item_translation`, since its rows skip the item access pass that would
    /// filter what such a join reads.
    fn check_base_table(
        &self,
        definition: &QueryDefinition,
        viewer: &UserContext,
    ) -> Result<Option<&'static super::types::GatherEntityTable>> {
        if let Some(entity) = super::types::gather_entity_table(definition) {
            if let Some(rel) = definition
                .relationships
                .iter()
                .find(|rel| matches!(rel.target_table.as_str(), "item" | "item_translation"))
            {
                anyhow::bail!(
                    "Query validation failed: a gather over '{}' may not join '{}'",
                    entity.table,
                    rel.target_table
                );
            }
            let permission = entity.permission_here();
            if !viewer.can(permission) {
                return Err(anyhow::Error::new(access::denied(viewer, permission)));
            }
            return Ok(Some(entity));
        }
        match definition.record_type.as_deref() {
            Some(record_name) => {
                let table = self
                    .record_types
                    .get()
                    .and_then(|registry| registry.get(record_name))
                    .map(|def| def.table.clone());
                match table {
                    Some(table) if is_denied_gather_table(&table) => anyhow::bail!(
                        "Query validation failed: record type '{record_name}' is stored in \
                         '{table}', which may not be read by a gather"
                    ),
                    Some(_) => Ok(None),
                    None => anyhow::bail!(
                        "gather references unknown lightweight-record type '{record_name}'"
                    ),
                }
            }
            None if definition.base_table == "item" => Ok(None),
            None => anyhow::bail!(
                "Query validation failed: base table '{}' is not a content table; a gather \
                 reads 'item', a registered record type, or an admin entity table",
                definition.base_table
            ),
        }
    }
}

/// The kernel's tables no gather definition may read, from any source, as a
/// base or a join: each one is in [`crate::plugin::kernel_tables`], which a
/// test checks. [`GATHER_DENIED_PLUGIN_TABLES`] are refused beside them.
///
/// Accounts, credentials, tokens, permissions, secrets and logs that record
/// them. It always wins over the joinable table registry and over a registered
/// record type's table. Any table whose name begins with `_sqlx` or `pg_` is
/// refused as well (see [`is_denied_gather_table`]).
pub(crate) const GATHER_DENIED_TABLES: &[&str] = &[
    "account_audit_key",
    "ai_provider_key",
    "pending_file_erasure",
    "users",
    "user_roles",
    "roles",
    "role_permissions",
    "plugin_permission",
    "api_tokens",
    "password_reset_tokens",
    "email_verification_tokens",
    "recovery_codes",
    "recovery_email_challenges",
    "webauthn_credentials",
    "user_tenant",
    "user_tenant_role",
    "security_audit_log",
    "site_config",
    "form_state_cache",
    "config_revision",
    "ai_conversation",
    "ai_proposal",
    "tool_proposal",
    "ai_usage_log",
    // Job payloads, which carry whatever a plugin queued.
    "plugin_queue",
    // Queued imports (B458): their errors quote the import file's content.
    "import_job",
];

/// Tables of the shipped plugins that no gather definition may read either.
pub(crate) const GATHER_DENIED_PLUGIN_TABLES: &[&str] = &[
    "oauth_client",
    "oauth_consent",
    "oauth_registered_client",
    "oauth_token_family",
    // The webhook signing secret is stored in plain text, and a gather with
    // no explicit fields projects every column.
    "webhook",
    // Delivered payloads and the endpoint's responses.
    "webhook_delivery",
];

/// Whether a gather route pattern (`/topics/{slug}`) matches `path`.
///
/// Segment by segment: a `{name}` segment matches any one non-empty segment,
/// anything else must be equal.
fn route_pattern_matches(pattern: &str, path: &str) -> bool {
    let pattern_parts: Vec<&str> = pattern.split('/').collect();
    let path_parts: Vec<&str> = path.split('/').collect();
    pattern_parts.len() == path_parts.len()
        && pattern_parts.iter().zip(&path_parts).all(|(pat, actual)| {
            if pat.starts_with('{') && pat.ends_with('}') {
                !actual.is_empty()
            } else {
                pat == actual
            }
        })
}

/// Whether `definition` lists the rows of every site: a network wide one, on the
/// network's own host.
fn crosses_sites(definition: &QueryDefinition) -> bool {
    definition.network_wide
        && crate::tenant_scope::current().is_some_and(|scope| scope.network_host)
}

/// Whether `field` is one every comment has, and no comment type adds.
fn is_a_comments_own(field: &str) -> bool {
    crate::content::comment_fields::OWN.contains(&field)
}

/// Whether `definition` lists comment items, beside others or not.
fn lists_comments(definition: &QueryDefinition) -> bool {
    definition.base_table == "item"
        && definition
            .kinds
            .iter()
            .any(|k| k == crate::content::kind::COMMENT_KIND)
}

/// Whether `definition` lists comments or may join them.
fn reaches_comments(definition: &QueryDefinition) -> bool {
    lists_comments(definition)
        || definition
            .relationships
            .iter()
            .any(|rel| rel.target_table.eq_ignore_ascii_case("item"))
}

/// Whether `table` is on the gather denylist.
pub(crate) fn is_denied_gather_table(table: &str) -> bool {
    GATHER_DENIED_TABLES.contains(&table)
        || GATHER_DENIED_PLUGIN_TABLES.contains(&table)
        || crate::plugin::kernel_tables::is_reserved_name(table)
}

/// Whether a column name looks like a secret, whichever table it comes from.
///
/// Defense in depth behind the table policy. A `fields.` path addresses a key
/// inside an item's JSONB fields, not a column, so only its first segment is a
/// column name.
fn is_secret_column(name: &str) -> bool {
    let column = name.split('.').next().unwrap_or(name);
    matches!(column, "pass" | "password" | "secret" | "token")
        || column.ends_with("_hash")
        || column.ends_with("_secret")
        || column.ends_with("_token")
}

/// Validate a table/alias name for use in queries.
///
/// ASCII alphanumeric + underscore only, must start with a letter or
/// underscore, max 63 chars (PostgreSQL identifier limit). Mirrors
/// `is_safe_identifier()` in `handlers.rs` for defense-in-depth at the
/// service-validation layer.
fn is_safe_table_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Validate a field name for use in queries.
///
/// Allows alphanumeric, underscores, and dots (for JSONB paths like `fields.body`).
/// Must be non-empty and start with a letter or underscore.
fn is_valid_field_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    // Infallible: non-empty string confirmed by is_empty() check above
    #[allow(clippy::unwrap_used)]
    let first = name.chars().next().unwrap();
    if !first.is_ascii_alphabetic() && first != '_' {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Whether `field` of `definition` reads a joined table: its `table_alias`
/// names one of the definition's relationships. Any other alias, the record's
/// own table name included, reads the base table.
fn reads_a_join(definition: &QueryDefinition, field: &super::types::QueryField) -> bool {
    field
        .table_alias
        .as_deref()
        .is_some_and(|alias| definition.relationships.iter().any(|r| r.name == alias))
}

/// Remove from a record gather's `fields` every field of the base table that
/// `def` does not declare, returning their names. A field whose alias names no
/// relationship reads the base table, so it loses the alias and is held to the
/// declaration like any other. Includes are not touched: each is resolved
/// against its own record type when it runs.
fn drop_undeclared_record_fields(
    definition: &mut QueryDefinition,
    def: &crate::content::RecordTypeDef,
) -> Vec<String> {
    let relationships: HashSet<String> = definition
        .relationships
        .iter()
        .map(|r| r.name.clone())
        .collect();
    let listed = !definition.fields.is_empty();
    let mut dropped = Vec::new();
    definition.fields.retain_mut(|field| {
        if field
            .table_alias
            .as_ref()
            .is_some_and(|alias| relationships.contains(alias))
        {
            return true;
        }
        field.table_alias = None;
        let keep = def.declares(&field.field_name);
        if !keep {
            dropped.push(field.field_name.clone());
        }
        keep
    });
    // An empty list means every declared field, so a gather that listed only
    // undeclared ones would widen to all of them. It keeps the record's id,
    // the least a row of it can carry.
    if listed && definition.fields.is_empty() {
        definition.fields.push(super::types::QueryField {
            field_name: "id".to_string(),
            table_alias: None,
            label: None,
        });
    }
    dropped
}

/// The name PostgreSQL gives a result column aliased `name`: identifiers
/// longer than 63 bytes are cut to 63, at a character boundary. A row from
/// `row_to_json` carries this key, so a listed field is looked for under it.
fn result_column_name(name: &str) -> &str {
    const MAX_IDENTIFIER_BYTES: usize = 63;
    if name.len() <= MAX_IDENTIFIER_BYTES {
        return name;
    }
    let mut end = MAX_IDENTIFIER_BYTES;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The SELECT list (over a page aliased `t`) that keeps only what `def`
/// declares: its structural columns, its field map's column targets, and, for
/// each JSONB column the map reaches into, an object holding only the mapped
/// paths. A path the row lacks comes back as JSON `null`.
fn record_projection(def: &crate::content::RecordTypeDef) -> String {
    use sea_query::{Alias, Expr, Func, PostgresQueryBuilder, Query, SimpleExpr};
    use std::collections::BTreeMap;

    /// The declared paths under one JSONB column: a key the map names whole,
    /// or one it reaches into.
    enum Node {
        Whole,
        Inner(BTreeMap<String, Node>),
    }

    fn insert(tree: &mut BTreeMap<String, Node>, path: &[&str]) {
        let Some((first, rest)) = path.split_first() else {
            return;
        };
        if rest.is_empty() {
            tree.insert((*first).to_string(), Node::Whole);
            return;
        }
        let node = tree
            .entry((*first).to_string())
            .or_insert_with(|| Node::Inner(BTreeMap::new()));
        if let Node::Inner(inner) = node {
            insert(inner, rest);
        }
    }

    /// `jsonb_build_object` over `tree`, reading each path from `source`. A
    /// call takes at most 100 arguments, so a wider level is built in parts
    /// joined with `||`.
    fn object(source: &SimpleExpr, tree: &BTreeMap<String, Node>) -> SimpleExpr {
        use sea_query::extension::postgres::PgExpr;
        let pairs: Vec<(String, SimpleExpr)> = tree
            .iter()
            .map(|(key, node)| {
                let at = source.clone().get_json_field(key.as_str());
                let value = match node {
                    Node::Whole => at,
                    Node::Inner(inner) => object(&at, inner),
                };
                (key.clone(), value)
            })
            .collect();
        let mut parts = pairs.chunks(50).map(|chunk| {
            let mut args: Vec<SimpleExpr> = Vec::with_capacity(chunk.len() * 2);
            for (key, value) in chunk {
                args.push(Expr::val(key.as_str()).into());
                args.push(value.clone());
            }
            SimpleExpr::from(Func::cust(Alias::new("jsonb_build_object")).args(args))
        });
        let first = parts
            .next()
            .unwrap_or_else(|| Func::cust(Alias::new("jsonb_build_object")).into());
        parts.fold(first, |acc, part| acc.concatenate(part))
    }

    let mut columns: Vec<&str> = Vec::new();
    let mut documents: BTreeMap<&str, BTreeMap<String, Node>> = BTreeMap::new();
    let mut targets: Vec<&str> = def.field_map.values().map(String::as_str).collect();
    targets.sort_unstable();
    for column in def.structural_columns().into_iter().chain(
        targets
            .iter()
            .copied()
            .filter(|target| !target.contains('.')),
    ) {
        if !columns.contains(&column) {
            columns.push(column);
        }
    }
    for target in targets {
        let mut segments = target.split('.');
        let Some(root) = segments.next() else {
            continue;
        };
        let path: Vec<&str> = segments.collect();
        if path.is_empty() || columns.contains(&root) {
            // A plain column, or a document the map also exposes whole.
            continue;
        }
        insert(documents.entry(root).or_default(), &path);
    }

    let page = Alias::new("t");
    let mut query = Query::select();
    for column in columns {
        query.column((page.clone(), Alias::new(column)));
    }
    for (root, tree) in &documents {
        let source = Expr::col((page.clone(), Alias::new(*root))).into();
        query.expr_as(object(&source, tree), Alias::new(*root));
    }
    query.to_string(PostgresQueryBuilder)
}

/// Remove from `row` every field of the record field access denied: its
/// physical target, and the key a listed field of it was returned under.
fn remove_denied_record_fields(
    row: &mut serde_json::Value,
    record_ctx: &RecordContext,
    decisions: &HashMap<String, bool>,
) {
    let denied = |logical: &str| !decisions.get(logical).copied().unwrap_or(true);
    for (logical_name, target) in &record_ctx.field_targets {
        if denied(logical_name) {
            remove_record_field(row, target);
        }
    }
    for (logical_name, key) in &record_ctx.listed_keys {
        if denied(logical_name)
            && let Some(object) = row.as_object_mut()
        {
            object.remove(key);
        }
    }
}

/// Remove a lightweight-record field's physical target from a `row_to_json`
/// result row (P11g / D-55), used when the FR-8 field seam denies the field.
///
/// A plain column target (`"location"`) drops the top-level key. A
/// `fields.`-rooted target (`"fields.capacity"`, nested `"fields.a.b"`) descends
/// the row's `fields` object and drops the leaf key. No-op if the row or the
/// intermediate path is not an object — a denied field that is simply absent from
/// the row needs no removal.
fn remove_record_field(row: &mut serde_json::Value, target: &str) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    match target.split_once('.') {
        // Plain column: drop the top-level key.
        None => {
            obj.remove(target);
        }
        // `fields.<path>`: descend the `fields` object to the leaf and drop it.
        Some((root, rest)) => {
            let Some(mut cursor) = obj.get_mut(root).and_then(|v| v.as_object_mut()) else {
                return;
            };
            let mut segments = rest.split('.').peekable();
            while let Some(segment) = segments.next() {
                if segments.peek().is_none() {
                    cursor.remove(segment);
                    return;
                }
                let Some(next) = cursor.get_mut(segment).and_then(|v| v.as_object_mut()) else {
                    return;
                };
                cursor = next;
            }
        }
    }
}

/// Maximum items per page (enforced by performance guardrails).
pub const MAX_ITEMS_PER_PAGE: u32 = 100;

/// A current-item field value in the shape a tag operator reads, or `None`
/// when that operator could find no tag in it and would drop the filter.
///
/// `HasAnyTag`/`HasAllTags` read every uuid out of a list, so they need at
/// least one. `HasTag`/`HasTagOrDescendants` read a single uuid: a field of
/// one tag (a one-element list, as a category reference stores it) becomes
/// that uuid; a field of several is not one tag, and with no constraint the
/// gather would list every row, so it counts as no value (`has_any_tag` is the
/// operator for "shares a tag"). Any other operator takes the value as it is.
fn usable_for_tag_operator(operator: &FilterOperator, value: FilterValue) -> Option<FilterValue> {
    match operator {
        FilterOperator::HasAnyTag | FilterOperator::HasAllTags => {
            (!value.as_uuid_list().is_empty()).then_some(value)
        }
        FilterOperator::HasTag | FilterOperator::HasTagOrDescendants => {
            match value.as_uuid_list().as_slice() {
                [only] => Some(FilterValue::Uuid(*only)),
                _ => None,
            }
        }
        _ => Some(value),
    }
}

/// Convert a JSON value read out of an item's `fields` into the [`FilterValue`]
/// a resolved [`ContextualValue::CurrentItemField`] carries.
///
/// A JSON array (a `CategoryReference` field's tag ids, stored as strings)
/// becomes a [`FilterValue::List`], which `HasAnyTag`/`HasAllTags` already know
/// how to read; a plain scalar becomes the matching `FilterValue` variant.
fn filter_value_from_json(value: &serde_json::Value) -> FilterValue {
    match value {
        serde_json::Value::Null => FilterValue::Null(()),
        serde_json::Value::Bool(b) => FilterValue::Boolean(*b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(FilterValue::Integer)
            .or_else(|| n.as_f64().map(FilterValue::Float))
            .unwrap_or(FilterValue::Null(())),
        serde_json::Value::String(s) => FilterValue::String(s.clone()),
        serde_json::Value::Array(items) => {
            FilterValue::List(items.iter().map(filter_value_from_json).collect())
        }
        serde_json::Value::Object(_) => FilterValue::Null(()),
    }
}

/// Extract a string value from a JSON item by field path.
///
/// Handles top-level fields (`"id"`), single-level JSONB paths (`"fields.story_id"`),
/// and nested JSONB paths (`"fields.nested.deep"`). Returns `None` for null or
/// missing values to prevent false matches.
pub fn extract_field_value(item: &serde_json::Value, field_path: &str) -> Option<String> {
    if let Some(jsonb_path) = field_path.strip_prefix("fields.") {
        // JSONB path — the row_to_json result has a "fields" key with a JSON object
        // strip "fields."
        let fields = item.get("fields")?;

        // Parse fields if it's a JSON string (some drivers return JSONB as text)
        let fields_obj = if fields.is_object() {
            std::borrow::Cow::Borrowed(fields)
        } else {
            let parsed: serde_json::Value = serde_json::from_str(fields.as_str()?).ok()?;
            std::borrow::Cow::Owned(parsed)
        };

        // Traverse nested path (e.g., "nested.deep" → fields["nested"]["deep"])
        let parts: Vec<&str> = jsonb_path.split('.').collect();
        let mut current = fields_obj.as_ref();
        for (i, part) in parts.iter().enumerate() {
            if i == parts.len() - 1 {
                return current.get(part).and_then(json_value_to_string);
            } else {
                current = current.get(part)?;
            }
        }
        None
    } else {
        item.get(field_path).and_then(json_value_to_string)
    }
}

/// Convert a JSON value to its string representation for comparison.
/// Returns `None` for null values to prevent false matches.
fn json_value_to_string(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Names of fields by the comment type that has them.
type CommentFieldNames = std::collections::BTreeMap<String, Vec<String>>;

/// Comment types by name, each with its fields; of several sites a name may come twice.
type CommentTypes = Vec<(String, Vec<trovato_sdk::types::FieldDefinition>)>;

/// The fields `types` add to those every comment has, by the type's name.
fn added_comment_fields(types: &CommentTypes) -> CommentFieldNames {
    let mut added = CommentFieldNames::new();
    for (name, fields) in types {
        let names = fields.iter().map(|f| f.field_name.clone());
        let names = names.filter(|f| !is_a_comments_own(f));
        added.entry(name.clone()).or_default().extend(names);
    }
    added
}

/// Whether anything in `row` may be a link to an item: a value of its `fields`,
/// or a column on its own ([`link_column`]).
fn holds_item_link(row: &serde_json::Value) -> bool {
    let whole = row.get("fields").and_then(serde_json::Value::as_object);
    whole.is_some_and(|fields| fields.values().any(super::item_links::names_an_item))
        || row
            .as_object()
            .is_some_and(|columns| columns.values().any(|value| link_column(value).is_some()))
}

/// The columns of a comment's or a profile's `row` that hold a link to an item, by their
/// name in the row, each read back from the text a column gives it as: of those
/// `field_map` ([`access::field_projection_map`]) says a field is in, without the ones
/// that `fields`, the type's, say are no `Link`.
fn link_columns(
    row: &serde_json::Value,
    field_map: &[(String, String)],
    fields: &[trovato_sdk::types::FieldDefinition],
) -> Vec<(String, serde_json::Value)> {
    let is_link = |name: &str| {
        let field = fields.iter().find(|f| f.field_name == name);
        field.is_none_or(|f| matches!(f.field_type, trovato_sdk::types::FieldType::Link))
    };
    field_map
        .iter()
        .filter(|(_, field)| is_link(field))
        .filter_map(|(key, _)| {
            let text = row.get(key)?.as_str()?;
            let holds = text.contains("\"target_item\"");
            let value = holds.then(|| serde_json::from_str(text))?.ok()?;
            Some((key.clone(), value))
        })
        .collect()
}

/// The item a column of a row names that is one `Link` value on its own, the
/// value's JSON as text.
fn link_column(value: &serde_json::Value) -> Option<Uuid> {
    let text = value.as_str()?;
    if !text.contains("\"target_item\"") {
        return None;
    }
    crate::content::field_value::link_target(&serde_json::from_str(text).ok()?)
}

/// The `id` of a gather row, as a string, when it has one.
///
/// A gather may project an explicit field list that omits `id`, in which case
/// the row has no item address to resolve and is left alone.
fn row_id(row: &serde_json::Value) -> Option<String> {
    match row.get("id")? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Whether a gather row carries an `author_id`. A gather may project an
/// explicit field list that omits it, same as [`row_id`] for `id`.
fn shows_author(row: &serde_json::Value) -> bool {
    row.get("author_id").is_some_and(|v| !v.is_null())
}

/// Each File or Media field of a row that names something: its name, whether it
/// is a Media field, and the files or the media items it names.
type NamedFiles = Vec<(String, bool, Vec<Uuid>)>;

/// The rows of `rows` that parse; the first that does not is kept in `failed`.
fn parsed<T>(rows: impl Iterator<Item = Result<T>>, failed: &mut Result<()>) -> Vec<T> {
    rows.filter_map(|row| match row {
        Ok(row) => Some(row),
        Err(e) => {
            if failed.is_ok() {
                *failed = Err(e);
            } else {
                tracing::error!(error = format!("{e:#}"), "a stored gather is not served");
            }
            None
        }
    })
    .collect()
}

/// An address a gather asks for that another gather of the site has.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path} is an address of the gather '{other}'. Give that one another address first.")]
pub struct AddressTaken {
    /// The address, as the gather that asks writes it.
    pub path: String,
    /// The gather that has it.
    pub other: String,
}

impl AddressTaken {
    /// The first address of `query` that `other` asks for too.
    pub fn between(query: &GatherQuery, other: &GatherQuery) -> Option<Self> {
        let theirs: HashSet<String> = crate::routes::live::claimed_paths(other)
            .iter()
            .map(|path| crate::routes::live::shape_of(path))
            .collect();
        crate::routes::live::claimed_paths(query)
            .into_iter()
            .find(|path| theirs.contains(&crate::routes::live::shape_of(path)))
            .map(|path| Self {
                path,
                other: other.query_id.clone(),
            })
    }
}

/// Whether `query` is served on the current request's host: everywhere,
/// except a network wide gather on a site's own host in `host` mode (see
/// [`QueryDefinition::network_wide`]).
///
/// A gather over a network only table (see
/// [`crate::tenant_scope::NETWORK_ONLY_TABLES`]) is never served on a site
/// host either, flag or not.
fn served_here(query: &GatherQuery) -> bool {
    !((query.definition.network_wide
        || crate::tenant_scope::is_network_only_table(&query.definition.base_table))
        && crate::tenant_scope::on_site_host())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Tests marked `SECURITY REGRESSION TEST` verify fixes for specific security
    //! findings from Epic 27. Do not remove without security review.

    use super::*;

    /// The denied tables are the kernel's, by the kernel's one list, and the
    /// ones kept beside them are not.
    #[test]
    fn the_denied_tables_are_a_subset_of_the_kernels() {
        for table in GATHER_DENIED_TABLES {
            assert!(
                crate::plugin::kernel_tables::is_kernel_table(table),
                "{table} is not a kernel table"
            );
        }
        for table in GATHER_DENIED_PLUGIN_TABLES {
            assert!(
                !crate::plugin::kernel_tables::is_kernel_table(table),
                "{table} is a kernel table: list it in GATHER_DENIED_TABLES"
            );
            assert!(is_denied_gather_table(table), "{table}");
        }
    }

    use crate::gather::types::{PagerConfig, PagerStyle, QuerySort, SortDirection};

    #[test]
    fn a_term_slug_withheld_by_field_access_is_never_read_back_for_its_url() {
        let stored = ("recipes".to_string(), Some("secret-slug".to_string()));
        // A whole-row read whose `slug` field access removed.
        let redacted = serde_json::json!({"id": "x", "category_id": "recipes"});
        assert_eq!(term_row_text(&redacted, "slug", &[], Some(&stored)), None);
        // An explicit list that asked for `slug`, removed the same way.
        let asked = vec!["id".to_string(), "slug".to_string()];
        assert_eq!(
            term_row_text(&redacted, "slug", &asked, Some(&stored)),
            None
        );
        // A list that never asked for it: read back to build the link.
        let title_only = vec!["id".to_string(), "label".to_string()];
        assert_eq!(
            term_row_text(&redacted, "slug", &title_only, Some(&stored)).as_deref(),
            Some("secret-slug")
        );
        assert_eq!(
            term_row_text(&redacted, "category_id", &[], Some(&stored)).as_deref(),
            Some("recipes")
        );
    }

    #[test]
    fn a_bound_category_is_one_scalar_on_the_base_table() {
        let filter = |value: FilterValue, alias: Option<&str>| QueryFilter {
            field: "category".to_string(),
            operator: FilterOperator::Equals,
            value,
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
            table_alias: alias.map(str::to_string),
        };
        assert_eq!(
            GatherService::bound_category(
                &filter(FilterValue::String("tags".into()), None),
                "category"
            )
            .as_deref(),
            Some("tags")
        );
        // A joined table's category does not bind the listed terms.
        assert_eq!(
            GatherService::bound_category(
                &filter(FilterValue::String("tags".into()), Some("peer")),
                "category"
            ),
            None
        );
        // A list is not one category, at save time or at run time.
        let list = QueryDefinition {
            record_type: Some(CATEGORY_TERM_RECORD_TYPE.to_string()),
            filters: vec![filter(
                FilterValue::List(vec![FilterValue::String("tags".into())]),
                None,
            )],
            ..Default::default()
        };
        assert!(
            GatherService::validate_definition(&list)
                .iter()
                .any(|e| e.contains("category-term")),
            "a list value is refused on save"
        );
    }

    #[test]
    fn route_pattern_matches_literal_and_named_segments() {
        assert!(route_pattern_matches("/devices/online", "/devices/online"));
        assert!(route_pattern_matches("/topics/{slug}", "/topics/rust"));
        assert!(route_pattern_matches(
            "/location/{country}/{city}",
            "/location/it/rome"
        ));
        assert!(!route_pattern_matches("/topics/{slug}", "/topics"));
        assert!(!route_pattern_matches("/topics/{slug}", "/topics/"));
        assert!(!route_pattern_matches("/topics/{slug}", "/topics/a/b"));
        assert!(!route_pattern_matches("/devices/online", "/devices"));
    }

    #[test]
    fn remove_record_field_drops_plain_column() {
        let mut row = serde_json::json!({"id": "x", "location": "Barga", "name": "Conf"});
        remove_record_field(&mut row, "location");
        assert!(row.get("location").is_none());
        assert!(row.get("name").is_some(), "other columns untouched");
    }

    #[test]
    fn remove_record_field_drops_jsonb_leaf() {
        let mut row = serde_json::json!({
            "id": "x",
            "fields": {"capacity": 500, "keep": "yes"}
        });
        remove_record_field(&mut row, "fields.capacity");
        let fields = row.get("fields").and_then(|v| v.as_object()).unwrap();
        assert!(!fields.contains_key("capacity"));
        assert!(fields.contains_key("keep"), "sibling JSONB keys untouched");
    }

    #[test]
    fn remove_record_field_noop_when_absent_or_not_object() {
        // Absent target: no panic, no change.
        let mut row = serde_json::json!({"id": "x"});
        remove_record_field(&mut row, "location");
        remove_record_field(&mut row, "fields.capacity");
        assert_eq!(row, serde_json::json!({"id": "x"}));
        // Non-object row: no-op.
        let mut scalar = serde_json::json!("not-an-object");
        remove_record_field(&mut scalar, "location");
        assert_eq!(scalar, serde_json::json!("not-an-object"));
    }

    fn record_def(fields: &[(&str, &str)]) -> crate::content::RecordTypeDef {
        crate::content::RecordTypeDef {
            name: "device".to_string(),
            plugin: "netgrasp".to_string(),
            table: "device_view".to_string(),
            id_column: "id".to_string(),
            title_column: "hostname".to_string(),
            created_column: "first_seen".to_string(),
            changed_column: "last_seen".to_string(),
            author_column: None,
            published_column: Some("visible".to_string()),
            field_map: fields
                .iter()
                .map(|(l, t)| ((*l).to_string(), (*t).to_string()))
                .collect(),
        }
    }

    #[test]
    fn record_projection_selects_only_declared_columns_and_paths() {
        let def = record_def(&[
            ("mac", "mac_address"),
            ("vendor", "fields.vendor"),
            ("port", "fields.net.port"),
        ]);
        let sql = record_projection(&def);
        assert_eq!(
            sql,
            "SELECT \"t\".\"id\", \"t\".\"hostname\", \"t\".\"first_seen\", \
             \"t\".\"last_seen\", \"t\".\"visible\", \"t\".\"mac_address\", \
             jsonb_build_object('net', jsonb_build_object('port', (\"t\".\"fields\" -> 'net') -> 'port'), \
             'vendor', \"t\".\"fields\" -> 'vendor') AS \"fields\""
        );
    }

    #[test]
    fn record_projection_exposes_a_document_whole_only_when_mapped_whole() {
        let def = record_def(&[("doc", "fields"), ("vendor", "fields.vendor")]);
        let sql = record_projection(&def);
        assert!(sql.ends_with("\"t\".\"fields\""), "{sql}");
        assert!(!sql.contains("jsonb_build_object"), "{sql}");
    }

    #[test]
    fn record_projection_builds_a_wide_document_in_parts() {
        let names: Vec<(String, String)> = (0..60)
            .map(|i| (format!("f{i:02}"), format!("fields.k{i:02}")))
            .collect();
        let pairs: Vec<(&str, &str)> = names
            .iter()
            .map(|(l, t)| (l.as_str(), t.as_str()))
            .collect();
        let sql = record_projection(&record_def(&pairs));
        assert_eq!(sql.matches("jsonb_build_object(").count(), 2, "{sql}");
        assert!(sql.contains(") || jsonb_build_object("), "{sql}");
    }

    #[test]
    fn result_column_name_cuts_at_63_bytes_on_a_character_boundary() {
        assert_eq!(result_column_name("short"), "short");
        let ascii = "a".repeat(70);
        assert_eq!(result_column_name(&ascii), &ascii[..63]);
        // 31 two-byte characters fill 62 bytes; the 32nd would end at 64.
        let wide = "é".repeat(40);
        assert_eq!(result_column_name(&wide).len(), 62);
    }

    #[test]
    fn dropping_every_listed_field_keeps_the_id_rather_than_widening() {
        let def = record_def(&[("mac", "mac_address")]);
        let mut definition: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "item",
            "record_type": "device",
            "fields": [{ "field_name": "secret_column" }],
        }))
        .unwrap();
        let dropped = drop_undeclared_record_fields(&mut definition, &def);
        assert_eq!(dropped, vec!["secret_column".to_string()]);
        let names: Vec<&str> = definition
            .fields
            .iter()
            .map(|f| f.field_name.as_str())
            .collect();
        assert_eq!(names, vec!["id"]);

        // An empty list stays empty: it already means every declared field.
        let mut definition: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "item",
            "record_type": "device",
        }))
        .unwrap();
        assert!(drop_undeclared_record_fields(&mut definition, &def).is_empty());
        assert!(definition.fields.is_empty());
    }

    #[test]
    fn a_denied_listed_record_field_is_removed_under_its_result_key() {
        let ctx = RecordContext {
            name: "device".to_string(),
            published_column: None,
            field_targets: [("vendor".to_string(), "fields.vendor".to_string())]
                .into_iter()
                .collect(),
            id_column: "id".to_string(),
            title_column: "title".to_string(),
            created_column: "created".to_string(),
            changed_column: "changed".to_string(),
            projection: None,
            listed_keys: vec![("vendor".to_string(), "vendor".to_string())],
        };
        let decisions: HashMap<String, bool> =
            [("vendor".to_string(), false)].into_iter().collect();
        let mut row = serde_json::json!({"id": "x", "vendor": "Acme"});
        remove_denied_record_fields(&mut row, &ctx, &decisions);
        assert_eq!(row, serde_json::json!({"id": "x"}));

        let allowed: HashMap<String, bool> = HashMap::new();
        let mut row = serde_json::json!({"id": "x", "vendor": "Acme"});
        remove_denied_record_fields(&mut row, &ctx, &allowed);
        assert_eq!(row, serde_json::json!({"id": "x", "vendor": "Acme"}));
    }

    #[test]
    fn gather_result_pagination() {
        let result = GatherResult::new(vec![], 100, 5, 10);

        assert_eq!(result.total, 100);
        assert_eq!(result.page, 5);
        assert_eq!(result.per_page, 10);
        assert_eq!(result.total_pages, 10);
        assert!(result.has_prev);
        assert!(result.has_next);
    }

    #[test]
    fn gather_result_first_page() {
        let result = GatherResult::new(vec![], 100, 1, 10);

        assert!(!result.has_prev);
        assert!(result.has_next);
    }

    #[test]
    fn gather_result_last_page() {
        let result = GatherResult::new(vec![], 100, 10, 10);

        assert!(result.has_prev);
        assert!(!result.has_next);
    }

    #[test]
    fn gather_result_empty() {
        let result = GatherResult::empty(1, 10);

        assert_eq!(result.total, 0);
        assert_eq!(result.total_pages, 0);
        assert!(!result.has_prev);
        assert!(!result.has_next);
    }

    #[test]
    fn gather_query_serialization() {
        let gq = GatherQuery {
            query_id: "recent_articles".to_string(),
            label: "Recent Articles".to_string(),
            description: Some("Shows recent blog posts".to_string()),
            definition: QueryDefinition {
                base_table: "item".to_string(),
                item_type: Some("blog".to_string()),
                sorts: vec![QuerySort {
                    as_listed: false,
                    table_alias: None,
                    field: "created".to_string(),
                    direction: SortDirection::Desc,
                    nulls: None,
                }],
                ..Default::default()
            },
            display: QueryDisplay {
                items_per_page: Some(10),
                pager: PagerConfig {
                    enabled: true,
                    style: PagerStyle::Full,
                    show_count: true,
                    zero_based: false,
                },
                ..Default::default()
            },
            plugin: "trovato_blog".to_string(),
            created: 1000,
            changed: 1000,
        };

        let json = serde_json::to_string(&gq).unwrap();
        let parsed: GatherQuery = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.query_id, "recent_articles");
        assert_eq!(parsed.definition.item_type, Some("blog".to_string()));
    }

    #[test]
    fn extract_field_value_top_level() {
        let item = serde_json::json!({"id": "abc-123", "status": 1});
        assert_eq!(
            extract_field_value(&item, "id"),
            Some("abc-123".to_string())
        );
        assert_eq!(extract_field_value(&item, "status"), Some("1".to_string()));
        assert_eq!(extract_field_value(&item, "missing"), None);
    }

    #[test]
    fn extract_field_value_jsonb_path() {
        let item = serde_json::json!({
            "id": "story-1",
            "fields": {"story_id": "story-1", "score": 42}
        });
        assert_eq!(
            extract_field_value(&item, "fields.story_id"),
            Some("story-1".to_string())
        );
        assert_eq!(
            extract_field_value(&item, "fields.score"),
            Some("42".to_string())
        );
        assert_eq!(extract_field_value(&item, "fields.missing"), None);
    }

    #[test]
    fn extract_field_value_uuid() {
        let uuid = Uuid::nil();
        let item = serde_json::json!({"id": uuid.to_string()});
        assert_eq!(extract_field_value(&item, "id"), Some(uuid.to_string()));
    }

    #[test]
    fn extract_field_value_nested_jsonb_path() {
        let item = serde_json::json!({
            "fields": {"meta": {"source": "reuters", "priority": 5}}
        });
        assert_eq!(
            extract_field_value(&item, "fields.meta.source"),
            Some("reuters".to_string())
        );
        assert_eq!(
            extract_field_value(&item, "fields.meta.priority"),
            Some("5".to_string())
        );
        assert_eq!(extract_field_value(&item, "fields.meta.missing"), None);
    }

    #[test]
    fn extract_field_value_null_returns_none() {
        let item = serde_json::json!({"id": null, "fields": {"story_id": null}});
        assert_eq!(extract_field_value(&item, "id"), None);
        assert_eq!(extract_field_value(&item, "fields.story_id"), None);
    }

    #[test]
    fn resolve_contextual_current_user() {
        let user_id = Uuid::now_v7();
        let context = QueryContext {
            current_user_id: Some(user_id),
            viewer: None,
            url_args: HashMap::new(),
            language: None,
            ..Default::default()
        };

        let def = QueryDefinition {
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.user_id".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::Contextual(ContextualValue::CurrentUser),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let (resolved, _) = GatherService::resolve_contextual_values(def, &context);
        match &resolved.filters[0].value {
            FilterValue::Uuid(u) => assert_eq!(*u, user_id),
            other => panic!("expected Uuid, got {other:?}"),
        }
    }

    #[test]
    fn resolve_contextual_current_user_anonymous() {
        let context = QueryContext::default();

        let def = QueryDefinition {
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.user_id".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::Contextual(ContextualValue::CurrentUser),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        // An anonymous viewer has no account to match: the gather is unsatisfiable
        // (it lists nothing), never one that matches an id standing for nobody.
        let (_, missing) = GatherService::resolve_contextual_values(def, &context);
        assert!(missing, "an anonymous viewer matches no one's rows");
    }

    // =======================================================================
    // G-EXPOSED-FILTER-NO-MATCH-ALL (Argus M3): an unanswered exposed filter
    // must match all, not nothing — and must not reach Postgres as `= ''`.
    // =======================================================================

    fn filter(field: &str, op: FilterOperator, value: FilterValue, exposed: bool) -> QueryFilter {
        QueryFilter {
            table_alias: None,
            field: field.to_string(),
            operator: op,
            value,
            exposed,
            exposed_label: None,
            widget: Default::default(),
        }
    }

    #[test]
    fn an_unanswered_exposed_filter_is_dropped_for_every_operator() {
        // The shape M1's `argus_article_list` shipped: an exposed `equals`
        // filter defaulting to `""`. Over a record type's real `uuid` column
        // that used to raise `invalid input syntax for type uuid: ""`.
        for op in [
            FilterOperator::Equals,
            FilterOperator::NotEquals,
            FilterOperator::Contains,
            FilterOperator::StartsWith,
            FilterOperator::EndsWith,
            FilterOperator::GreaterThan,
            FilterOperator::LessThan,
            FilterOperator::In,
            FilterOperator::FullTextSearch,
        ] {
            assert!(
                GatherService::exposed_filter_is_unanswered(&filter(
                    "topic_id",
                    op.clone(),
                    FilterValue::String(String::new()),
                    true,
                )),
                "{op:?} with a blank exposed value must place no constraint"
            );
        }
    }

    #[test]
    fn an_answered_exposed_filter_still_constrains() {
        assert!(!GatherService::exposed_filter_is_unanswered(&filter(
            "topic_id",
            FilterOperator::Equals,
            FilterValue::String("a-topic".into()),
            true,
        )));
    }

    #[test]
    fn a_non_exposed_filter_is_never_dropped() {
        // A definition-authored filter means what it says, including `= ''`.
        assert!(!GatherService::exposed_filter_is_unanswered(&filter(
            "fields.slug",
            FilterOperator::Equals,
            FilterValue::String(String::new()),
            false,
        )));
    }

    #[test]
    fn a_valueless_operator_survives_being_exposed_and_unset() {
        for op in [FilterOperator::IsNull, FilterOperator::IsNotNull] {
            assert!(
                !GatherService::exposed_filter_is_unanswered(&filter(
                    "fields.retired_at",
                    op,
                    FilterValue::Null(()),
                    true,
                )),
                "IsNull/IsNotNull are complete without a value"
            );
        }
    }

    #[test]
    fn an_exposed_contextual_filter_survives_until_it_is_resolved() {
        // Dropped here it could never resolve; and once resolved, an anonymous
        // `CurrentUser` is the nil uuid, which must keep constraining.
        assert!(!GatherService::exposed_filter_is_unanswered(&filter(
            "fields.user_id",
            FilterOperator::Equals,
            FilterValue::Contextual(ContextualValue::CurrentUser),
            true,
        )));
        assert!(!GatherService::exposed_filter_is_unanswered(&filter(
            "fields.user_id",
            FilterOperator::Equals,
            FilterValue::Uuid(Uuid::nil()),
            true,
        )));
    }

    #[test]
    fn resolve_contextual_url_arg_absent_carries_no_constraint() {
        // `/stories/topic` with no `?topic=` is the contextual plane's version
        // of the same defect: it used to resolve to `""` and error over a uuid
        // column. `Null` is skipped by every operator in the query builder.
        let def = QueryDefinition {
            filters: vec![filter(
                "topic_id",
                FilterOperator::Equals,
                FilterValue::Contextual(ContextualValue::UrlArg("topic".into())),
                false,
            )],
            ..Default::default()
        };

        let (resolved, _) = GatherService::resolve_contextual_values(def, &QueryContext::default());
        assert!(
            resolved.filters[0].value.is_null(),
            "an absent url arg must not become an empty string, got {:?}",
            resolved.filters[0].value
        );
    }

    #[test]
    fn resolve_contextual_current_time() {
        let context = QueryContext::default();
        let before = chrono::Utc::now().timestamp();

        let def = QueryDefinition {
            filters: vec![QueryFilter {
                table_alias: None,
                field: "created".to_string(),
                operator: FilterOperator::LessThan,
                value: FilterValue::Contextual(ContextualValue::CurrentTime),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let (resolved, _) = GatherService::resolve_contextual_values(def, &context);
        let after = chrono::Utc::now().timestamp();

        match &resolved.filters[0].value {
            FilterValue::Integer(ts) => {
                assert!(*ts >= before && *ts <= after);
            }
            other => panic!("expected Integer, got {other:?}"),
        }
    }

    #[test]
    fn resolve_contextual_url_arg() {
        let mut url_args = HashMap::new();
        url_args.insert("category".to_string(), "tech".to_string());
        let context = QueryContext {
            current_user_id: None,
            viewer: None,
            url_args,
            language: None,
            ..Default::default()
        };

        let def = QueryDefinition {
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.category".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::Contextual(ContextualValue::UrlArg("category".to_string())),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let (resolved, _) = GatherService::resolve_contextual_values(def, &context);
        match &resolved.filters[0].value {
            FilterValue::String(s) => assert_eq!(s, "tech"),
            other => panic!("expected String, got {other:?}"),
        }
    }

    #[test]
    fn resolve_contextual_current_date() {
        let context = QueryContext::default();
        let before = chrono::Local::now().format("%Y-%m-%d").to_string();

        let def = QueryDefinition {
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.field_start_date".to_string(),
                operator: FilterOperator::GreaterOrEqual,
                value: FilterValue::Contextual(ContextualValue::CurrentDate),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let (resolved, _) = GatherService::resolve_contextual_values(def, &context);
        let after = chrono::Local::now().format("%Y-%m-%d").to_string();

        match &resolved.filters[0].value {
            FilterValue::String(s) => {
                assert!(
                    s >= &before && s <= &after,
                    "expected date between {before} and {after}, got {s}"
                );
            }
            other => panic!("expected String date, got {other:?}"),
        }
    }

    // ── B186: CurrentItem / CurrentItemField ────────────────────────────

    #[test]
    fn resolve_contextual_current_item_id() {
        let item_id = Uuid::now_v7();
        let context = QueryContext {
            current_item_id: Some(item_id),
            ..Default::default()
        };

        let def = QueryDefinition {
            filters: vec![filter(
                "id",
                FilterOperator::NotEquals,
                FilterValue::Contextual(ContextualValue::CurrentItem),
                false,
            )],
            ..Default::default()
        };

        let (resolved, missing) = GatherService::resolve_contextual_values(def, &context);
        assert!(!missing);
        match &resolved.filters[0].value {
            FilterValue::Uuid(u) => assert_eq!(*u, item_id),
            other => panic!("expected Uuid, got {other:?}"),
        }
    }

    #[test]
    fn resolve_contextual_current_item_id_missing_is_flagged() {
        // No current item (a gather listing, the front page): the filter must
        // not silently resolve to an unconstrained value, or a tile asking for
        // "the other articles" would show every article.
        let def = QueryDefinition {
            filters: vec![filter(
                "id",
                FilterOperator::NotEquals,
                FilterValue::Contextual(ContextualValue::CurrentItem),
                false,
            )],
            ..Default::default()
        };

        let (resolved, missing) =
            GatherService::resolve_contextual_values(def, &QueryContext::default());
        assert!(missing, "no current item must be flagged as missing");
        assert!(resolved.filters[0].value.is_null());
    }

    #[test]
    fn resolve_contextual_current_item_field() {
        let item_id = Uuid::now_v7();
        let context = QueryContext {
            current_item_id: Some(item_id),
            current_item_fields: Some(serde_json::json!({
                "tags": [Uuid::now_v7().to_string(), Uuid::now_v7().to_string()]
            })),
            ..Default::default()
        };

        let def = QueryDefinition {
            filters: vec![filter(
                "fields.tags",
                FilterOperator::HasAnyTag,
                FilterValue::Contextual(ContextualValue::CurrentItemField("tags".to_string())),
                false,
            )],
            ..Default::default()
        };

        let (resolved, missing) = GatherService::resolve_contextual_values(def, &context);
        assert!(!missing);
        match &resolved.filters[0].value {
            FilterValue::List(items) => {
                assert_eq!(items.len(), 2);
            }
            other => panic!("expected List, got {other:?}"),
        }
    }

    #[test]
    fn resolve_contextual_current_item_field_missing_is_flagged() {
        let def = QueryDefinition {
            filters: vec![filter(
                "fields.tags",
                FilterOperator::HasAnyTag,
                FilterValue::Contextual(ContextualValue::CurrentItemField("tags".to_string())),
                false,
            )],
            ..Default::default()
        };

        let (resolved, missing) =
            GatherService::resolve_contextual_values(def, &QueryContext::default());
        assert!(missing);
        assert!(resolved.filters[0].value.is_null());
    }

    #[test]
    fn resolve_contextual_current_item_field_for_single_tag_operators() {
        // `has_tag`/`has_tag_or_descendants` read one uuid; a category
        // reference stores a list. One tag becomes that uuid; several, or a
        // non-tag, leave no usable value and the gather renders nothing —
        // never a list the builder would drop the filter from.
        let only = Uuid::now_v7();
        for operator in [FilterOperator::HasTag, FilterOperator::HasTagOrDescendants] {
            let resolve = |fields: serde_json::Value| {
                let context = QueryContext {
                    current_item_id: Some(Uuid::now_v7()),
                    current_item_fields: Some(fields),
                    ..Default::default()
                };
                let def = QueryDefinition {
                    filters: vec![filter(
                        "fields.tags",
                        operator.clone(),
                        FilterValue::Contextual(ContextualValue::CurrentItemField(
                            "tags".to_string(),
                        )),
                        false,
                    )],
                    ..Default::default()
                };
                let (resolved, missing) = GatherService::resolve_contextual_values(def, &context);
                (resolved.filters[0].value.clone(), missing)
            };

            let (value, missing) = resolve(serde_json::json!({ "tags": [only.to_string()] }));
            assert!(!missing, "{operator:?}");
            assert_eq!(value.as_uuid(), Some(only), "{operator:?}: {value:?}");

            let (value, missing) = resolve(serde_json::json!({ "tags": only.to_string() }));
            assert!(!missing, "{operator:?}");
            assert_eq!(value.as_uuid(), Some(only), "{operator:?}: {value:?}");

            for fields in [
                serde_json::json!({ "tags": [Uuid::now_v7().to_string(), Uuid::now_v7().to_string()] }),
                serde_json::json!({ "tags": ["not-a-tag-id"] }),
            ] {
                let (_, missing) = resolve(fields.clone());
                assert!(missing, "{operator:?} with {fields}");
            }
        }
    }

    #[test]
    fn resolve_contextual_current_item_field_without_a_value_renders_nothing() {
        // The item exists but carries no value for this field (absent, null,
        // an empty list): nothing can share it, so the gather must render
        // nothing, not drop the filter and list every row.
        for fields in [
            serde_json::json!({}),
            serde_json::json!({ "tags": null }),
            serde_json::json!({ "tags": [] }),
            serde_json::json!({ "tags": ["not-a-tag-id"] }),
        ] {
            let context = QueryContext {
                current_item_id: Some(Uuid::now_v7()),
                current_item_fields: Some(fields),
                ..Default::default()
            };

            let def = QueryDefinition {
                filters: vec![filter(
                    "fields.tags",
                    FilterOperator::HasAnyTag,
                    FilterValue::Contextual(ContextualValue::CurrentItemField("tags".to_string())),
                    false,
                )],
                ..Default::default()
            };

            let (resolved, missing) = GatherService::resolve_contextual_values(def, &context);
            assert!(missing);
            assert!(resolved.filters[0].value.is_null());
        }
    }

    #[test]
    fn validate_definition_valid() {
        let def = QueryDefinition::default();
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.is_empty(),
            "default definition should be valid: {errors:?}"
        );
    }

    #[test]
    fn validate_definition_empty_base_table() {
        let def = QueryDefinition {
            base_table: "".to_string(),
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(errors.iter().any(|e| e.contains("Base table is required")));
    }

    // SECURITY REGRESSION TEST — Story 27.2: SQL injection in table name rejected
    #[test]
    fn validate_definition_invalid_table_name() {
        let def = QueryDefinition {
            base_table: "item; DROP TABLE users".to_string(),
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(errors.iter().any(|e| e.contains("invalid characters")));
    }

    #[test]
    fn validate_definition_too_many_joins() {
        use crate::gather::types::{JoinType, QueryRelationship};
        let def = QueryDefinition {
            relationships: (0..4)
                .map(|i| QueryRelationship {
                    mode: Default::default(),
                    conditions: Vec::new(),
                    local_table: None,
                    name: format!("rel_{i}"),
                    target_table: format!("table_{i}"),
                    join_type: JoinType::Inner,
                    local_field: "id".to_string(),
                    foreign_field: "fk_id".to_string(),
                })
                .collect(),
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(errors.iter().any(|e| e.contains("Too many relationships")));
    }

    // SECURITY REGRESSION TEST — Story 27.2: invalid relationship table rejected
    #[test]
    fn validate_definition_invalid_relationship_table() {
        use crate::gather::types::{JoinType, QueryRelationship};
        let def = QueryDefinition {
            relationships: vec![QueryRelationship {
                mode: Default::default(),
                conditions: Vec::new(),
                local_table: None,
                name: "bad_rel".to_string(),
                target_table: "bad table!".to_string(),
                join_type: JoinType::Inner,
                local_field: "id".to_string(),
                foreign_field: "fk_id".to_string(),
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(errors.iter().any(|e| e.contains("invalid characters")));
    }

    #[test]
    fn max_items_per_page_constant() {
        assert_eq!(MAX_ITEMS_PER_PAGE, 100);
    }

    #[test]
    fn is_valid_field_name_basic() {
        assert!(super::is_valid_field_name("status"));
        assert!(super::is_valid_field_name("created"));
        assert!(super::is_valid_field_name("fields.body"));
        assert!(super::is_valid_field_name("_internal"));
        assert!(super::is_valid_field_name("search_vector"));
    }

    // SECURITY REGRESSION TEST — Story 27.2: SQL injection in field names rejected
    #[test]
    fn is_valid_field_name_rejects_invalid() {
        assert!(!super::is_valid_field_name(""));
        assert!(!super::is_valid_field_name("1bad"));
        assert!(!super::is_valid_field_name("field; DROP TABLE"));
        assert!(!super::is_valid_field_name("field'name"));
        assert!(!super::is_valid_field_name("field name"));
    }

    // SECURITY REGRESSION TEST — Story 27.2: SQL injection in filter field rejected
    #[test]
    fn validate_definition_invalid_filter_field() {
        let def = QueryDefinition {
            filters: vec![QueryFilter {
                table_alias: None,
                field: "status; DROP TABLE".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::Integer(1),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("Filter field")),
            "should reject invalid filter field: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: invalid sort field rejected
    #[test]
    fn validate_definition_invalid_sort_field() {
        let def = QueryDefinition {
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "bad field!".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("Sort field")),
            "should reject invalid sort field: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: SQL injection in select field rejected
    #[test]
    fn validate_definition_invalid_select_field() {
        use crate::gather::types::QueryField;
        let def = QueryDefinition {
            fields: vec![QueryField {
                field_name: "fields.body'; DROP TABLE".to_string(),
                table_alias: None,
                label: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("Select field")),
            "should reject invalid select field: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: invalid table alias rejected
    #[test]
    fn validate_definition_invalid_table_alias() {
        use crate::gather::types::QueryField;
        let def = QueryDefinition {
            fields: vec![QueryField {
                field_name: "id".to_string(),
                table_alias: Some("bad table!".to_string()),
                label: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("table alias")),
            "should reject invalid table alias: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: Unicode table alias rejected (ASCII-only)
    #[test]
    fn validate_definition_unicode_table_alias_rejected() {
        use crate::gather::types::QueryField;
        let def = QueryDefinition {
            fields: vec![QueryField {
                field_name: "id".to_string(),
                table_alias: Some("café".to_string()),
                label: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("table alias")),
            "should reject unicode table alias: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: base table starting with digit rejected
    #[test]
    fn validate_definition_base_table_starts_with_digit() {
        let def = QueryDefinition {
            base_table: "123table".to_string(),
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("Base table")),
            "should reject base table starting with digit: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: invalid relationship alias rejected
    #[test]
    fn validate_definition_invalid_rel_name() {
        use crate::gather::types::QueryRelationship;
        let def = QueryDefinition {
            relationships: vec![QueryRelationship {
                mode: Default::default(),
                conditions: Vec::new(),
                local_table: None,
                name: "bad alias!".to_string(),
                target_table: "users".to_string(),
                join_type: crate::gather::types::JoinType::Inner,
                local_field: "user_id".to_string(),
                foreign_field: "id".to_string(),
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("Relationship alias")),
            "should reject invalid relationship name: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: table alias exceeding 63 chars rejected
    #[test]
    fn validate_definition_long_table_alias_rejected() {
        use crate::gather::types::QueryField;
        let def = QueryDefinition {
            fields: vec![QueryField {
                field_name: "id".to_string(),
                table_alias: Some("a".repeat(64)),
                label: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("table alias")),
            "should reject table alias exceeding 63 chars: {errors:?}"
        );
    }

    // SECURITY REGRESSION TEST — a gather may not join the account table, and
    // the refusal names the table rather than failing on syntax.
    #[test]
    fn validate_definition_refuses_users_join() {
        let def = QueryDefinition {
            relationships: vec![join("u", "users")],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("'users'")),
            "join to users must be refused by name: {errors:?}"
        );
    }

    #[test]
    fn validate_definition_refuses_every_denied_table() {
        // Spelled out rather than read from the policy constant, so shrinking
        // the constant fails this test instead of silently shrinking it too.
        let denied = [
            "users",
            "user_roles",
            "roles",
            "role_permissions",
            "plugin_permission",
            "api_tokens",
            "password_reset_tokens",
            "email_verification_tokens",
            "recovery_codes",
            "recovery_email_challenges",
            "webauthn_credentials",
            "user_tenant",
            "user_tenant_role",
            "security_audit_log",
            "site_config",
            "form_state_cache",
            "config_revision",
            "ai_conversation",
            "ai_proposal",
            "tool_proposal",
            "ai_usage_log",
            "oauth_client",
            "oauth_consent",
            "oauth_registered_client",
            "oauth_token_family",
            "webhook",
            "webhook_delivery",
            "plugin_queue",
            "_sqlx_migrations",
            "pg_authid",
            "pg_shadow",
        ];
        for table in denied {
            let as_join = QueryDefinition {
                relationships: vec![join("t", table)],
                ..Default::default()
            };
            let errors = GatherService::validate_definition(&as_join);
            assert!(
                errors.iter().any(|e| e.contains(&format!("'{table}'"))),
                "join to {table} must be refused: {errors:?}"
            );

            let as_base = QueryDefinition {
                base_table: table.to_string(),
                ..Default::default()
            };
            let errors = GatherService::validate_definition(&as_base);
            assert!(
                errors.iter().any(|e| e.contains(&format!("'{table}'"))),
                "base table {table} must be refused: {errors:?}"
            );
        }
    }

    #[test]
    fn validate_definition_accepts_category_tag_join() {
        let def = QueryDefinition {
            relationships: vec![join("tag", "category_tag")],
            fields: vec![crate::gather::types::QueryField {
                field_name: "label".to_string(),
                table_alias: Some("tag".to_string()),
                label: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.is_empty(),
            "category_tag join is allowed: {errors:?}"
        );
    }

    #[test]
    fn validate_definition_refuses_join_outside_allowlist() {
        let def = QueryDefinition {
            relationships: vec![join("s", "stage")],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("'stage'")),
            "a join target off the allowlist is refused by name: {errors:?}"
        );
    }

    #[test]
    fn validate_definition_refuses_secret_column_on_any_alias() {
        let def = QueryDefinition {
            fields: vec![crate::gather::types::QueryField {
                field_name: "pass".to_string(),
                table_alias: Some("u".to_string()),
                label: None,
            }],
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors.iter().any(|e| e.contains("'pass'")),
            "secret column must be refused: {errors:?}"
        );

        for name in [
            "password",
            "secret",
            "token",
            "token_hash",
            "client_secret",
            "reset_token",
        ] {
            let def = QueryDefinition {
                fields: vec![crate::gather::types::QueryField {
                    field_name: name.to_string(),
                    table_alias: None,
                    label: None,
                }],
                filters: vec![QueryFilter {
                    table_alias: None,
                    field: name.to_string(),
                    operator: FilterOperator::Equals,
                    value: FilterValue::String(String::new()),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                }],
                sorts: vec![QuerySort {
                    as_listed: false,
                    table_alias: None,
                    field: name.to_string(),
                    direction: SortDirection::Asc,
                    nulls: None,
                }],
                ..Default::default()
            };
            let errors = GatherService::validate_definition(&def);
            assert_eq!(
                errors
                    .iter()
                    .filter(|e| e.contains(&format!("'{name}'")))
                    .count(),
                3,
                "{name} refused as field, filter and sort: {errors:?}"
            );
        }
    }

    #[test]
    fn validate_definition_refuses_bad_include() {
        use crate::gather::types::IncludeDefinition;
        let child = QueryDefinition {
            relationships: vec![join("u", "users")],
            ..Default::default()
        };
        let mut includes = HashMap::new();
        includes.insert(
            "authors".to_string(),
            IncludeDefinition {
                definition: child,
                parent_field: "id".to_string(),
                child_field: "id".to_string(),
                singular: false,
                display: None,
            },
        );
        let def = QueryDefinition {
            includes,
            ..Default::default()
        };
        let errors = GatherService::validate_definition(&def);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("authors") && e.contains("'users'")),
            "an include that joins users invalidates the parent: {errors:?}"
        );
    }

    fn join(alias: &str, table: &str) -> crate::gather::types::QueryRelationship {
        crate::gather::types::QueryRelationship {
            mode: Default::default(),
            conditions: Vec::new(),
            local_table: None,
            name: alias.to_string(),
            target_table: table.to_string(),
            join_type: crate::gather::types::JoinType::Left,
            local_field: "author_id".to_string(),
            foreign_field: "id".to_string(),
        }
    }

    /// A service whose database is unreachable: every query fails fast.
    fn service_without_a_database() -> Arc<GatherService> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .expect("a lazy pool");
        let metrics = Arc::new(Metrics::new());
        GatherService::new(
            pool.clone(),
            CategoryService::new(pool, Duration::from_secs(60), metrics.clone()),
            Arc::new(GatherExtensionRegistry::new()),
            GatherConfig {
                ttl: Duration::from_secs(60),
                max_page_size: 100,
                access: GatherAccessConfig::default(),
            },
            None,
            metrics,
        )
    }

    /// A failed alias lookup is not cached as "no alias": once the database
    /// answers again, the next feed request must find the alias, not keep
    /// publishing the raw gather path until the TTL runs out.
    #[tokio::test]
    async fn a_failed_outbound_alias_lookup_is_not_cached() {
        let service = service_without_a_database();
        assert_eq!(
            service.outbound_alias_for_gather("blog_listing").await,
            None
        );
        assert!(
            service
                .outbound_alias_cache
                .get(&(None, "blog_listing".to_string()))
                .is_none(),
            "a lookup that failed must leave nothing cached"
        );
    }

    /// A lookup that read `url_alias` before a clear must not put its answer
    /// back after the clear, or the old alias outlives the write that
    /// replaced it for the full TTL. A lookup with no clear in between is
    /// cached as before.
    #[tokio::test]
    async fn an_outbound_alias_read_before_a_clear_is_not_cached_after_it() {
        let service = service_without_a_database();

        let started = service.outbound_alias_generation();
        service.clear_outbound_alias_cache();
        service.remember_outbound_alias("blog_listing", started, Some(("/old".to_string(), 1)));
        assert!(
            service
                .outbound_alias_cache
                .get(&(None, "blog_listing".to_string()))
                .is_none(),
            "an answer read before the clear must not be cached after it"
        );

        let started = service.outbound_alias_generation();
        service.remember_outbound_alias("blog_listing", started, Some(("/blog".to_string(), 2)));
        assert_eq!(
            service
                .outbound_alias_cache
                .get(&(None, "blog_listing".to_string())),
            Some(Some(("/blog".to_string(), 2)))
        );
    }
}
