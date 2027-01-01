//! Full-text search service.
//!
//! Uses PostgreSQL tsvector columns with GIN indexes for efficient
//! full-text search across content items.

/// The longest search or autocomplete query any API accepts, in bytes: the
/// JSON API and the MCP tools refuse a longer one alike.
pub const MAX_QUERY_LENGTH: usize = 1000;

/// The most words and phrases a search takes ([`SearchService::has_too_many_words`]), each
/// counted once however often it is typed, and none that is too common to be indexed.
pub const MAX_WORDS: usize = entries::MAX_PIECES;

/// The time a statement of a search may take, as a gather's. A search that takes longer
/// is given up ([`SearchTimedOut`]): it holds a connection that other pages wait for.
pub(crate) const STATEMENT_TIMEOUT: &str = crate::gather::SITE_STATEMENT_TIMEOUT;

/// A statement of a search took longer than it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the search took too long")]
pub struct SearchTimedOut;

impl SearchTimedOut {
    /// What a caller is told.
    pub const TOLD: &'static str =
        "The search took too long and was stopped. Search for fewer or less common words.";

    /// Whether `error` is this.
    pub fn is(error: &anyhow::Error) -> bool {
        error.downcast_ref::<Self>().is_some()
    }
}

/// What a caller is told of a query with too many words.
pub fn too_many_words_told() -> String {
    format!("a search takes at most {MAX_WORDS} different words or phrases")
}

pub mod analytics;
pub(crate) mod entries;
pub mod index_queue;
pub mod prompts;
pub mod sentiment;
pub mod settings;
pub(crate) mod site_limits;
pub(crate) mod snippet;
pub mod weights;

pub use entries::CommentsRead;
pub use settings::{PriorityPage, SearchSettings};

use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use tracing::debug;
use uuid::Uuid;

use crate::cache::CacheLayer;
use analytics::SearchAnalytics;

/// Reduce a query to the form it is compared and counted in: trimmed,
/// internal whitespace collapsed, lowercased.
///
/// The one definition: the expansion cache keys on it and search analytics
/// stores it (after removing identifying tokens).
pub fn normalize_query(query: &str) -> String {
    query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A content type's two search switches, stored under `settings.search` in
/// its `item_type` row (so config export and import carry them with the type).
///
/// Both default to on: a type with no `search` key, which is every type on a
/// site that never opened the screen, is searched with its comments. Only an
/// explicit `false` turns one off. Both backends honour them: the Pagefind
/// export leaves the type's items (or their comments) out, the
/// `item_search_vector` SQL function gives an item of a type left out no words,
/// and a search reads both keys for the comments (`entries`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSwitches {
    /// Whether the type's items are in search at all.
    pub include: bool,
    /// Whether the type's items are found by their published comments.
    pub comments: bool,
}

impl Default for SearchSwitches {
    fn default() -> Self {
        Self {
            include: true,
            comments: true,
        }
    }
}

impl SearchSwitches {
    /// The `settings` key the switches live under.
    pub const SETTINGS_KEY: &'static str = "search";

    /// Read the switches out of a type's `settings`. Anything that is not an
    /// explicit `false` reads as on.
    pub fn from_settings(settings: &serde_json::Value) -> Self {
        let switch = |name: &str| {
            settings
                .get(Self::SETTINGS_KEY)
                .and_then(|s| s.get(name))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
        };
        Self {
            include: switch("include"),
            comments: switch("comments"),
        }
    }
}

/// Whether a field type carries text that search indexes: `Text` (string),
/// `TextLong` (long text, with or without a summary), `Link` (its `title`,
/// never its `uri`, and nothing of one that names an item, which not every
/// viewer is shown) and `List` (the label of its stored key, not the key
/// itself). Files, references, numbers, dates, booleans, Telephone and
/// structured fields do not.
///
/// Both backends index the same fields: the Pagefind export
/// (`cron::pagefind::SearchFieldKind`) and the `item_search_vector` SQL
/// function, which reads the same field list and kinds out of
/// `item_type.settings`.
pub fn is_text_field(field_type: &trovato_sdk::types::FieldType) -> bool {
    use trovato_sdk::types::FieldType;
    matches!(
        field_type,
        FieldType::Text { .. } | FieldType::TextLong | FieldType::Link | FieldType::List
    )
}

/// Search result with ranking information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    /// Item ID.
    pub id: Uuid,
    /// Item type/bundle.
    pub item_type: String,
    /// Item title.
    pub title: String,
    /// Relevance rank (higher is better).
    pub rank: f32,
    /// Snippet with highlighted matches.
    pub snippet: Option<String>,
    /// When the item was created, for the `search_result` lens's date.
    #[serde(default)]
    pub created: i64,
}

/// How a search orders its results (B257). Every order ends on the item id,
/// so two rows never tie and a page boundary never repeats or skips a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SearchSort {
    /// Best match first (the default): the items that hold every word themselves
    /// before those found by their comments, each by rank, then newest, then id.
    #[default]
    Relevance,
    /// Most recently created first.
    Newest,
    /// Oldest first.
    Oldest,
    /// Title, A to Z, ignoring case.
    Title,
}

impl SearchSort {
    /// Every sort, in the order the search form lists them.
    pub const ALL: [Self; 4] = [Self::Relevance, Self::Newest, Self::Oldest, Self::Title];

    /// The sort a `sort` parameter names; anything else (absent, empty,
    /// unknown) is [`Self::Relevance`], never an error.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("newest") => Self::Newest,
            Some("oldest") => Self::Oldest,
            Some("title") => Self::Title,
            _ => Self::Relevance,
        }
    }

    /// The parameter value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Newest => "newest",
            Self::Oldest => "oldest",
            Self::Title => "title",
        }
    }

    /// The label the search form shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "Relevance",
            Self::Newest => "Newest first",
            Self::Oldest => "Oldest first",
            Self::Title => "Title",
        }
    }

    /// The `ORDER BY` terms over the columns of what was found (`found` in
    /// [`SearchService::search_with`]): fixed strings, never built from input.
    fn order_by(self) -> &'static str {
        match self {
            // What holds every word itself, then what needs its comments for one.
            Self::Relevance => "found.own DESC, found.rank DESC, found.created DESC, found.id DESC",
            Self::Newest => "found.created DESC, found.id DESC",
            Self::Oldest => "found.created ASC, found.id ASC",
            Self::Title => "found.title_key ASC, found.id ASC",
        }
    }
}

/// What a search narrows to, on top of what the viewer may see (B257). Both
/// restrictions go into the one `WHERE` the count and the page share, so a
/// total and a pager stay right.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    /// Content types to keep; empty keeps every type. A name no type has
    /// simply matches nothing.
    pub types: Vec<String>,
    /// Only these item ids, when set (a plugin's own grouping). `Some(vec![])`
    /// matches nothing.
    pub item_ids: Option<Vec<Uuid>>,
    /// The order of the results.
    pub sort: SearchSort,
}

/// Largest id restriction a search takes; a longer one is refused by the
/// caller (the host call answers an error), never truncated.
pub const MAX_RESTRICT_IDS: usize = 10_000;

/// The filter's `WHERE` terms: the types bound at `$types` and the id
/// restriction bound at `$ids`. Every statement of a search (the plugin
/// region, the count, the page) takes its restriction from here, so they
/// cannot disagree about which rows are in.
fn filter_sql(types: usize, ids: usize) -> String {
    format!(
        "(cardinality(${types}::text[]) = 0 OR item.type = ANY(${types}::text[])) \
         AND (${ids}::uuid[] IS NULL OR item.id = ANY(${ids}::uuid[]))"
    )
}

/// What a search may return to a viewer: the single statement the count query
/// and the page query are both built from, so they agree by construction and
/// a total can never count a row the page does not show (B248).
///
/// Resolved once per request by
/// [`crate::content::ItemService::search_visibility`] — never per row, and
/// never again for a later page of the same query. See that method's docs for
/// the rule itself; this struct is only its answer.
#[derive(Debug, Clone)]
pub struct SearchVisibility {
    /// An administrator or the background principal: every status, on every
    /// requested stage, as [`crate::content::ItemService::check_access`]'s own
    /// first rule grants them.
    pub admin_bypass: bool,
    /// The stages a row may be found on: the requested ones that exist,
    /// less any Internal one for the anonymous visitor; see
    /// [`crate::content::ItemService::search_visibility`].
    pub stage_ids: Vec<Uuid>,
    /// The viewer's id, bound as `$3` in both statements: read by the status
    /// rule's own unpublished shape, and by a site rule that grants the
    /// viewer their own items. `None` when neither reads it, including for
    /// an anonymous visitor.
    pub own_unpublished_author: Option<Uuid>,
    /// Group rules (B298b): the predicate the item check's group step
    /// answers with, for this viewer, inside both statements. `None` when
    /// the site has no group types or the viewer bypasses them: the
    /// statements are then exactly what they were before groups.
    pub group: Option<crate::group::GroupPredicate>,
    /// The site rule (B401): [`crate::access::sql::site_rule_sql`] for this
    /// viewer over the requested stages, what the item check answers for an
    /// ungoverned row no plugin has an opinion on. When set it replaces the
    /// status rule above, so search admits what the check allows: an
    /// Internal stage's items to the signed in viewers the check shows them
    /// to, unpublished items to a holder of a grant for them, and nothing
    /// published to a viewer without `access content`. `None` keeps the
    /// status rule, for a caller that decided its own narrower rule
    /// ([`Self::public`]).
    pub site_rule: Option<crate::access::sql::SiteRule>,
    /// The plugins' part of the rule, when a plugin answers
    /// `tap_item_access`: the rows a plugin may decide, and who asks the
    /// plugins about them. `None` when no plugin answers.
    pub plugins: Option<PluginCheck>,
    /// Only titles are matched, ranked and quoted: every field is hidden from
    /// this viewer ([`crate::content::ItemService::hides_every_field`]), and the
    /// search vector is made of them. No comment is read then.
    pub titles_only: bool,
    /// What of the comments on an item it is found by.
    pub comments: CommentsRead,
}

/// The rows of a search a plugin's `tap_item_access` may decide, and how to
/// ask (B401). A plugin's answer cannot be written in SQL, so search finds
/// the matching rows in its region (ungoverned, on a stage the viewer
/// may read, not opened by the published fast path), asks the plugins about
/// each through its judge, and adds the ones a plugin opens to both
/// statements and takes out the ones a plugin shuts. Its results and its
/// total are then the item check's answer on plugin decided rows too.
#[derive(Clone)]
pub struct PluginCheck {
    /// A SQL expression over the `item` row, the query builder's escaped
    /// output: the rows a plugin may decide.
    pub(crate) region: String,
    /// The declared item fields plugins read (B411), as an expression over
    /// the `item` row ([`crate::access::sql::declared_fields_sql`]): the
    /// region query selects it as the rows' `fields`. `None` when no plugin
    /// declared any, and the query reads no field.
    pub(crate) fields_sql: Option<String>,
    /// Who asks the plugins.
    pub(crate) judge: Arc<dyn PluginJudge>,
}

impl std::fmt::Debug for PluginCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginCheck")
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

/// A row a plugin may decide: what a plugin's `tap_item_access` is told
/// about it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RegionRow {
    /// The item.
    pub id: Uuid,
    /// Its type.
    #[sqlx(rename = "type")]
    pub item_type: String,
    /// Its author.
    pub author_id: Uuid,
    /// Its status, 1 when published.
    pub status: i16,
    /// Its stage.
    pub stage_id: Uuid,
    /// Its kind's code (`item.kind`). The region holds content alone, so
    /// the judge reads it to keep the Kind step's answer on every row.
    pub kind: i16,
    /// The fields plugins declared they read for its type, with their
    /// stored values (B411); JSON null when none are declared for it.
    #[sqlx(default)]
    pub fields: serde_json::Value,
}

/// Where the plugins change the answer for rows of the region: the rows the
/// item check allows only because a plugin granted them, and the rows it
/// refuses only because a plugin denied them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginCorrection {
    /// Allowed by a plugin's Grant, refused by the site rule.
    pub granted: Vec<Uuid>,
    /// Refused by a plugin's Deny, allowed by the site rule.
    pub denied: Vec<Uuid>,
}

impl PluginCorrection {
    /// Whether no plugin changed any answer.
    pub fn is_empty(&self) -> bool {
        self.granted.is_empty() && self.denied.is_empty()
    }
}

/// Asks the plugins about the rows of a search's plugin region.
#[async_trait::async_trait]
pub trait PluginJudge: Send + Sync {
    /// Where the plugins change the item check's answer for `rows`.
    async fn judge(&self, rows: Vec<RegionRow>) -> PluginCorrection;
}

/// How many rows of a search's plugin region are asked about, at most. A
/// search matching more leaves its plugin decided rows to the per page
/// check, which logs it.
pub const PLUGIN_REGION_LIMIT: i64 = 1_000;

/// The place in `$1`, the texts of a query ([`entries::Asked::texts`]), of the whole
/// query: PostgreSQL counts an array from one.
const WHOLE: &str = "to_tsquery('english', ($1::text[])[1])";

/// Whether an item's stored search vector holds the whole query by itself.
const MATCHES: &str = "item.search_vector @@ to_tsquery('english', ($1::text[])[1])";

/// What a word found in a comment is worth: PostgreSQL's `ts_rank` of one word of the
/// weight D. Everything a comment says is worth that and no more, whichever comment says
/// it and however often, so the rank needs none of them read.
const COMMENT_RANK: f32 = 0.060_792_7;

/// The words of the item's title alone.
const TITLE_VECTOR: &str = "to_tsvector('english', COALESCE(item.title, ''))";

impl SearchVisibility {
    /// The condition an item is found by what `asked` asks for (`$1`, its texts) with:
    /// its own words and those of its comments ([`entries`]).
    ///
    /// On titles alone it still reads the stored vector, which is empty for a
    /// type search does not find and has the index. It asks that one for the
    /// words only when none is excluded: a row left out for a word its title
    /// does not hold would say that a hidden field does.
    fn matching(&self, asked: &entries::Asked) -> String {
        if !self.titles_only {
            return asked.sql(entries::Finds::Content, &self.comments, &|at| {
                format!("to_tsquery('english', ($1::text[])[{}])", at + 1)
            });
        }
        let whole = asked.texts().first().map_or("", String::as_str);
        let stored = if whole.contains('!') {
            "item.search_vector <> ''::tsvector"
        } else {
            MATCHES
        };
        format!("{stored} AND {TITLE_VECTOR} @@ {WHOLE}")
    }

    /// Whether an item holds every word itself, and its rank. One that needs a comment
    /// for a word is ranked by the words it has, and never below what the comment is
    /// worth ([`COMMENT_RANK`]).
    fn ranked(&self, asked: &entries::Asked) -> (String, String) {
        if self.titles_only {
            return (
                "TRUE".to_string(),
                format!("ts_rank({TITLE_VECTOR}, {WHOLE})"),
            );
        }
        let any = asked.any_wanted() + 1;
        let rank = format!(
            "CASE WHEN {MATCHES} THEN ts_rank(item.search_vector, {WHOLE}) \
             ELSE GREATEST(ts_rank(item.search_vector, \
                                   to_tsquery('english', ($1::text[])[{any}])), \
                           {COMMENT_RANK}::real) END"
        );
        (format!("({MATCHES})"), rank)
    }

    /// The `WHERE` clause both search statements share, with `matching`
    /// ([`Self::matching`]) as its condition on the words. `$1` is the texts
    /// of the query, `$2` the stage list and `$3` the viewer's id for their own
    /// items (bound in every shape, read only by the ones that need it).
    /// Fixed strings where it can, so Postgres plans each shape on its own
    /// instead of one plan with an `OR` that never prunes.
    fn predicate(&self, matching: &str) -> String {
        // A site rule that says "published" and nothing else is the status
        // rule below, which keeps its fixed statement and its plan.
        if !self.admin_bypass
            && let Some(rule) = self.site_rule.as_ref().filter(|r| !r.is_published_only())
        {
            // A governed row is decided by the group rule alone and an
            // ungoverned one by the site rule alone, as the item check
            // decides them. Its content part, and content alone beside the
            // group rule, which names no kind: a media item has a vector, for
            // the media library, and search returns none.
            let rule = match &self.group {
                Some(group) => format!(
                    "kind = 0 AND {}",
                    group.deciding_governed_rows(rule.content_sql())
                ),
                None => format!("({})", rule.content_sql()),
            };
            return format!("{matching} AND {rule} AND stage_id = ANY($2)");
        }
        let Some(group) = &self.group else {
            return format!("{matching} {}", self.site_predicate());
        };
        // A governed row is decided by the group rule alone, as the item
        // check decides it, so a group that grants this viewer an
        // unpublished item is not hidden by the status rule; an ungoverned
        // row by the status rule alone.
        let status = if self.own_unpublished_author.is_some() {
            "status = 1 OR author_id = $3"
        } else {
            "status = 1"
        };
        format!(
            "{matching} AND kind = 0 AND {} AND stage_id = ANY($2)",
            group.with_site_rule(status)
        )
    }

    /// The item check's answer for this viewer as one SQL expression over
    /// the `item` row, without the search text, the stage list or the
    /// plugins: `TRUE` for the bypass, else the site rule for an ungoverned
    /// row and the group predicate for a governed one, as
    /// [`Self::predicate`] decides them. For a listing of something items
    /// vouch for (the media library, B437) rather than of the items
    /// themselves. The site rule's author placeholder is whatever the
    /// caller asked [`crate::content::ItemService`] to build it with. The
    /// content part of the site rule: the items that vouch are content (a
    /// media item is vouched for by them, `crate::access::files`).
    pub(crate) fn item_rule_sql(&self) -> String {
        if self.admin_bypass {
            return "TRUE".to_string();
        }
        let site = self
            .site_rule
            .as_ref()
            .map_or(crate::access::sql::PUBLISHED_ONLY, |r| r.content_sql());
        match &self.group {
            Some(group) => group.deciding_governed_rows(site),
            None => format!("({site})"),
        }
    }

    /// [`Self::item_rule_sql`] with the plugins' answers taken in, for a
    /// listing of things items vouch for (the media library, B437). The
    /// plugins are asked about the rows of their region that `candidates`
    /// (a SQL condition over the `item` row) selects on [`Self::stage_ids`],
    /// once, as [`Self::plugin_correction`] asks for a search: a row a plugin
    /// denies is taken out and one a plugin grants is added, so the rule is
    /// the item check's answer on plugin decided rows too. When more rows
    /// than [`PLUGIN_REGION_LIMIT`] match, or they cannot be read, the whole
    /// region is left out: the listing fails closed.
    pub(crate) async fn item_rule_with_plugins(&self, pool: &PgPool, candidates: &str) -> String {
        let rule = self.item_rule_sql();
        let Some(plugins) = self.plugins.as_ref().filter(|_| !self.admin_bypass) else {
            return rule;
        };
        // A governed row is decided by group rules before any plugin.
        let ungoverned = self
            .group
            .as_ref()
            .map(|g| format!(" AND NOT ({})", g.governed_sql()))
            .unwrap_or_default();
        let rows: std::result::Result<Vec<RegionRow>, sqlx::Error> = sqlx::query_as(
            // Built from the region, the group predicate and the caller's
            // condition, whose names and ids the query builder escaped, and
            // compile-time constants: no raw input.
            AssertSqlSafe(format!(
                "SELECT id, type, author_id, status, stage_id, kind{fields} FROM item \
                 WHERE stage_id = ANY($1){tenant} AND ({region}){ungoverned} AND ({candidates}) \
                 LIMIT $2",
                // The declared keys of the declared types alone, as search
                // reads them (B411).
                fields = plugins
                    .fields_sql
                    .as_deref()
                    .map(|f| format!(", COALESCE({f}, 'null'::jsonb) AS fields"))
                    .unwrap_or_default(),
                region = plugins.region,
                tenant = crate::tenant_scope::sql_filter("tenant_id"),
            )),
        )
        .bind(&self.stage_ids)
        .bind(PLUGIN_REGION_LIMIT + 1)
        .fetch_all(pool)
        .await;
        let shut_region = || format!("(({rule}) AND NOT (({}){ungoverned}))", plugins.region);
        let rows = match rows {
            Ok(rows) if rows.len() as i64 <= PLUGIN_REGION_LIMIT => rows,
            Ok(_) => {
                tracing::warn!(
                    limit = PLUGIN_REGION_LIMIT,
                    "a listing matched more rows a plugin may decide than are asked about; \
                     it leaves them out"
                );
                return shut_region();
            }
            Err(e) => {
                tracing::warn!(error = %e, "the rows plugins decide could not be read; \
                     the listing leaves them out");
                return shut_region();
            }
        };
        if rows.is_empty() {
            return rule;
        }
        let correction = plugins.judge.judge(rows).await;
        let mut rule = format!("({rule})");
        if !correction.denied.is_empty() {
            rule = format!(
                "({rule} AND item.id NOT IN {})",
                crate::access::sql::id_list(&correction.denied)
            );
        }
        if !correction.granted.is_empty() {
            rule = format!(
                "({rule} OR item.id IN {})",
                crate::access::sql::id_list(&correction.granted)
            );
        }
        rule
    }

    /// [`Self::predicate`] with the plugins' answers on the rows they
    /// decide: the rows a plugin denied, bound at `$denied`, taken out, and
    /// the rows a plugin granted, bound at `$granted`, added. Unchanged when
    /// no plugin changed an answer.
    ///
    /// In a `host` mode scope the whole of it is limited to the request's
    /// site (hosted tenancy part 6), granted rows included, so neither the
    /// count nor the page reaches another site's item. Outside a scope (a
    /// single site) the statement is unchanged.
    fn predicate_with(
        &self,
        matching: &str,
        correction: &PluginCorrection,
        denied: usize,
        granted: usize,
    ) -> String {
        let predicate = self.predicate(matching);
        let predicate = if correction.is_empty() {
            predicate
        } else {
            format!(
                "(({predicate}) AND item.id <> ALL(${denied}::uuid[])) \
                 OR item.id = ANY(${granted}::uuid[])"
            )
        };
        // The site first, then the rest: group rules only narrow what the
        // tenant filter admits (hosted tenancy part 7).
        match crate::tenant_scope::sql_condition("item.tenant_id") {
            Some(tenant) => format!("{tenant} AND ({predicate})"),
            None => predicate,
        }
    }

    /// The one statement of a search. What the query finds is read once (`found`), and the
    /// total, the types, the page and the rows a plugin may decide are of that, so they
    /// agree. Its binds are those of [`SearchService::search_with`]. `correction` is what
    /// the plugins changed; while it is empty, `undecided` names the rows they may decide,
    /// at most one more than they are asked about, and is `NULL` where there are none of
    /// any type. `types` are all types with `every_type`, before the filter keeps some.
    ///
    /// The snippet is `ts_headline` over the title and body with tags stripped, highlighted
    /// with fixed markers that [`snippet::render`] escapes and turns into `<mark>` (B123).
    fn search_sql(
        &self,
        asked: &entries::Asked,
        filter: &SearchFilter,
        limited: &site_limits::LimitedTypes,
        correction: &PluginCorrection,
        every_type: bool,
    ) -> String {
        let (own, rank) = self.ranked(asked);
        let order = filter.sort.order_by();
        let region = self.plugin_region().filter(|_| correction.is_empty());
        let kept = "(cardinality($8::text[]) = 0 OR found.type = ANY($8::text[]))";
        format!(
            r#"
            WITH found AS MATERIALIZED (
                SELECT
                    item.id,
                    item.type,
                    {own} AS own,
                    ({rank}) * COALESCE(boost.factor, 1.0::real) AS rank,
                    item.created,
                    COALESCE({shown}, FALSE) AS shown,
                    COALESCE({region}, FALSE) AS undecided{title_key}
                FROM item
                LEFT JOIN unnest($6::text[], $7::real[]) AS boost(item_type, factor)
                    ON boost.item_type = item.type
                -- Every row that is shown or that a plugin may decide is one of these.
                WHERE {matching} AND item.kind = 0 AND item.stage_id = ANY($2){tenant}
                  AND {restriction}
            )
            SELECT of_all.total, of_all.types, numnode({WHOLE}) AS terms, {undecided}, page.*
            FROM (
                SELECT COUNT(*) FILTER (WHERE found.shown AND {kept}) AS total,
                       {types} AS types
                FROM found
            ) of_all
            LEFT JOIN (
                SELECT
                    row_number() OVER (ORDER BY {order}) AS place,
                    item.id,
                    item.type,
                    item.title,
                    found.rank,
                    ts_headline(
                        'english',
                        -- B123: tags stripped from the source before
                        -- highlighting; see crate::search::snippet.
                        {source},
                        {WHOLE},
                        '{options}'
                    ) AS snippet,
                    item.created
                FROM (
                    SELECT found.* FROM found WHERE found.shown AND {kept}
                    ORDER BY {order} LIMIT $4 OFFSET $5
                ) found
                JOIN item ON item.id = found.id
            ) page ON TRUE
            ORDER BY page.place
            "#,
            matching = self.matching(asked),
            shown = self.predicate_with("TRUE", correction, 10, 11),
            tenant = crate::tenant_scope::sql_filter("item.tenant_id"),
            region = region.as_deref().unwrap_or("FALSE"),
            undecided = if region.is_some() {
                format!(
                    "CASE WHEN EXISTS (SELECT 1 FROM found WHERE found.undecided) THEN \
                     ARRAY(SELECT found.id FROM found WHERE found.undecided AND {kept} \
                           LIMIT {}) END AS undecided",
                    PLUGIN_REGION_LIMIT + 1
                )
            } else {
                "NULL::uuid[] AS undecided".to_string()
            },
            restriction = if every_type {
                "($9::uuid[] IS NULL OR item.id = ANY($9::uuid[]))".to_string()
            } else {
                filter_sql(8, 9)
            },
            title_key = if filter.sort == SearchSort::Title {
                ", lower(item.title) AS title_key"
            } else {
                ""
            },
            types = if every_type {
                "COALESCE(array_agg(DISTINCT found.type ORDER BY found.type) \
                          FILTER (WHERE found.shown), '{}')"
            } else {
                "NULL::text[]"
            },
            source = if self.titles_only {
                snippet::TITLE_SQL.to_string()
            } else {
                limited.snippet_source(snippet::SOURCE_SQL, snippet::TITLE_SQL)
            },
            options = snippet::HEADLINE_OPTIONS,
        )
    }

    /// The plugins' answers on the rows of this search they may decide
    /// (`$1` the texts of the query, `$2` the stage list): nothing when no plugin
    /// answers `tap_item_access`, or when more rows than
    /// [`PLUGIN_REGION_LIMIT`] match.
    async fn plugin_correction(
        &self,
        pool: &PgPool,
        asked: &entries::Asked,
        filter: &SearchFilter,
    ) -> Result<PluginCorrection> {
        let Some(plugins) = self.plugins.as_ref().filter(|_| !self.admin_bypass) else {
            return Ok(PluginCorrection::default());
        };
        // A governed row is decided by group rules before any plugin.
        let ungoverned = self
            .group
            .as_ref()
            .map(|g| format!(" AND NOT ({})", g.governed_sql()))
            .unwrap_or_default();
        let mut tx = timed(pool).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            // Built from compile-time constants, the region and the group
            // predicate, whose names and ids the query builder escaped: no
            // raw input.
            AssertSqlSafe(format!(
                "SELECT item.id FROM item \
                 WHERE {matching} \
                 AND stage_id = ANY($2){tenant} AND ({region}){ungoverned} \
                 AND {restriction} LIMIT $3",
                matching = self.matching(asked),
                region = plugins.region,
                tenant = crate::tenant_scope::sql_filter("tenant_id"),
                restriction = filter_sql(4, 5),
            )),
        )
        .persistent(false)
        .bind(asked.texts())
        .bind(&self.stage_ids)
        .bind(PLUGIN_REGION_LIMIT + 1)
        .bind(&filter.types)
        .bind(filter.item_ids.as_deref())
        .fetch_all(&mut *tx)
        .await
        .map_err(given_up)
        .context("failed to find the rows plugins decide")?;
        // Given back before the plugins are asked, who may need one.
        tx.commit().await.context("failed to end a search")?;
        self.judged(pool, ids).await
    }

    /// The condition on `item` of the rows a plugin may decide, among those on a stage the
    /// viewer may read: none without plugins, or for who bypasses them.
    fn plugin_region(&self) -> Option<String> {
        let plugins = self.plugins.as_ref().filter(|_| !self.admin_bypass)?;
        // A governed row is decided by group rules before any plugin.
        let ungoverned = self
            .group
            .as_ref()
            .map(|g| format!(" AND NOT ({})", g.governed_sql()))
            .unwrap_or_default();
        Some(format!("({}){ungoverned}", plugins.region))
    }

    /// The plugins' answers on `ids`, rows they may decide. None when they are more than
    /// [`PLUGIN_REGION_LIMIT`].
    async fn judged(&self, pool: &PgPool, ids: Vec<Uuid>) -> Result<PluginCorrection> {
        let Some(plugins) = self.plugins.as_ref().filter(|_| !ids.is_empty()) else {
            return Ok(PluginCorrection::default());
        };
        if ids.len() as i64 > PLUGIN_REGION_LIMIT {
            tracing::warn!(
                limit = PLUGIN_REGION_LIMIT,
                "search matched more rows a plugin may decide than are asked about; \
                 the per page check decides them"
            );
            return Ok(PluginCorrection::default());
        }
        let rows: Vec<RegionRow> = sqlx::query_as(
            // Built from constants and the declared fields, whose names the query
            // builder escaped: no raw input.
            AssertSqlSafe(format!(
                "SELECT id, type, author_id, status, stage_id, kind{fields} FROM item \
                 WHERE id = ANY($1)",
                // The declared keys of the declared types alone, never a whole field
                // document, and no field on a site no plugin declares any on (B411).
                fields = plugins
                    .fields_sql
                    .as_deref()
                    .map(|f| format!(", COALESCE({f}, 'null'::jsonb) AS fields"))
                    .unwrap_or_default(),
            )),
        )
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to read the rows plugins decide")?;
        Ok(plugins.judge.judge(rows).await)
    }

    /// The rest of the statement's `WHERE` without group rules: one of three fixed
    /// strings. Search finds content alone, whoever asks, through the literal
    /// `kind = 0`: the administrator may open an item of another kind, but it
    /// is not the site's content.
    fn site_predicate(&self) -> &'static str {
        if self.admin_bypass {
            "AND kind = 0 AND stage_id = ANY($2)"
        } else if self.own_unpublished_author.is_some() {
            "AND kind = 0 AND (status = 1 OR author_id = $3) AND stage_id = ANY($2)"
        } else {
            "AND kind = 0 AND status = 1 AND stage_id = ANY($2)"
        }
    }

    /// Published content on exactly `stage_ids`, with no admin bypass and no
    /// own-unpublished inclusion: the shape
    /// [`crate::content::ItemService::search_visibility`] resolves for an
    /// anonymous visitor. For a caller that has already decided the stage
    /// list itself — a test, or a retrieval path with its own narrower rule —
    /// rather than a visitor's request.
    pub fn public(stage_ids: impl Into<Vec<Uuid>>) -> Self {
        Self {
            admin_bypass: false,
            stage_ids: stage_ids.into(),
            own_unpublished_author: None,
            group: None,
            site_rule: None,
            plugins: None,
            titles_only: false,
            comments: CommentsRead::default(),
        }
    }
}

/// Collection of search results with pagination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResults {
    /// Search query used.
    pub query: String,
    /// Matching results.
    pub results: Vec<SearchResult>,
    /// Total count of matches.
    pub total: i64,
    /// Current page offset.
    pub offset: i64,
    /// Page size limit.
    pub limit: i64,
    /// The query held no word that can be searched for: only words too common
    /// to index (`a`, `it's`) or punctuation (`&`). Nothing was searched, and
    /// the results page says why rather than only "no results".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_terms: bool,
    /// The types of what the query finds, whichever the search was narrowed to, where
    /// they were asked for ([`SearchService::search_offering_types`]).
    #[serde(default, skip)]
    pub types: Option<Vec<String>>,
}

/// One lexeme, or a phrase of them: what a search word or a `"quoted
/// phrase"` builds into before it is rendered as `to_tsquery` syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Term {
    /// A bare word: matches as a prefix.
    Word(String),
    /// Words from inside a `"quoted phrase"`, in order: matches only as that
    /// exact phrase, never as a prefix.
    Phrase(Vec<String>),
}

/// A word or phrase, with whether a leading `-` excluded it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Unit {
    negate: bool,
    term: Term,
}

/// One piece of the query as `websearch_to_tsquery` would read it: a word or
/// phrase (possibly negated), or the `or` keyword joining the group before it
/// to the one after.
enum Token {
    Unit(Unit),
    Or,
}

/// Split cleaned query text into the units `websearch_to_tsquery` understands:
/// bare words, `"quoted phrases"`, the `or` keyword, and one or more leading
/// `-` that exclude the word or phrase they are attached to (with or without
/// a space: `-word` and `- word` both exclude `word`). Each leading `-`
/// toggles the negation rather than adding another one, as
/// `websearch_to_tsquery` reads them: `--word` cancels back out to a plain
/// match, `---word` excludes it again. A unit built of punctuation alone
/// (`&`, a lone `-`, `""`) holds no letter or digit and is dropped here,
/// before it ever reaches SQL.
fn tokenize_query(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < len {
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        // Each leading `-` toggles the negation, as `websearch_to_tsquery`
        // reads it: `--word` (or `- -word`) cancels back out to a plain
        // match, it does not double-exclude. Only the dashes consumed here,
        // before the word starts, count; a dash inside the word (`e-mail`)
        // is part of the word, not another negation.
        let mut negate = false;
        let mut saw_dash = false;
        while i < len && chars[i] == '-' {
            negate = !negate;
            saw_dash = true;
            i += 1;
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
        }
        if saw_dash && i >= len {
            break;
        }

        if chars[i] == '"' {
            i += 1;
            let start = i;
            while i < len && chars[i] != '"' {
                i += 1;
            }
            let inner: String = chars[start..i].iter().collect();
            if i < len {
                i += 1; // the closing quote; an unterminated phrase runs to the end
            }
            let words: Vec<String> = inner
                .split_whitespace()
                .filter(|w| w.chars().any(char::is_alphanumeric))
                .map(str::to_string)
                .collect();
            if !words.is_empty() {
                tokens.push(Token::Unit(Unit {
                    negate,
                    term: Term::Phrase(words),
                }));
            }
            continue;
        }

        let start = i;
        while i < len && !chars[i].is_whitespace() && chars[i] != '"' {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        if !negate && word.eq_ignore_ascii_case("or") {
            tokens.push(Token::Or);
        } else if word.chars().any(char::is_alphanumeric) {
            tokens.push(Token::Unit(Unit {
                negate,
                term: Term::Word(word),
            }));
        }
    }

    tokens
}

/// Quote a lexeme as a `to_tsquery` string literal: wrapped in single quotes,
/// with every single quote and backslash in it doubled, so the text inside
/// is never read as tsquery syntax, whatever punctuation, markup or quoting
/// the visitor typed. `to_tsquery` still runs the quoted text through the
/// `english` configuration's own tokenizer and dictionary (the same
/// stemming and stop word handling `websearch_to_tsquery` uses), so
/// `'foo''s'` normalizes to `foo` exactly as it would unquoted.
fn quote_lexeme(word: &str) -> String {
    let escaped = word.replace('\\', "\\\\").replace('\'', "''");
    format!("'{escaped}'")
}

/// Render one unit as `to_tsquery` syntax: a bare word quoted with `:*`
/// appended for a prefix match, or a phrase's words quoted and joined with
/// `<->` for an exact match with no prefix, each negated with `!` if a
/// leading `-` excluded it (a negated multi-word phrase is parenthesized:
/// `!` binds tighter than `<->`, so `!'a' <-> 'b'` would only negate `a`).
fn render_unit(unit: &Unit) -> String {
    match &unit.term {
        Term::Word(word) => {
            let lexeme = format!("{}:*", quote_lexeme(word));
            if unit.negate {
                format!("!{lexeme}")
            } else {
                lexeme
            }
        }
        Term::Phrase(words) => {
            let phrase = words
                .iter()
                .map(|w| quote_lexeme(w))
                .collect::<Vec<_>>()
                .join(" <-> ");
            if unit.negate {
                if words.len() > 1 {
                    format!("!({phrase})")
                } else {
                    format!("!{phrase}")
                }
            } else {
                phrase
            }
        }
    }
}

/// Turn cleaned query text (HTML already stripped, entities already decoded)
/// into a `to_tsquery` argument that matches a typed word as a prefix.
///
/// `websearch_to_tsquery` (B160) reads a visitor's query as Drupal's search
/// syntax without ever failing to parse, but it has no prefix operator, so
/// `kernel` stopped finding `kerneltrap`. This builds the same syntax by
/// hand instead: [`tokenize_query`] splits the text into words, phrases,
/// `or` and `-exclusions`; [`render_unit`] renders each as `to_tsquery`
/// syntax with every lexeme [`quote_lexeme`]-quoted, so no character the
/// visitor typed is ever read as tsquery syntax, only as the text inside a
/// quoted literal. A bare word gets `:*` appended for the prefix match; a
/// quoted phrase does not, so it still matches only as that phrase.
///
/// Units are ANDed together within a group, groups split on `or` are ORed:
/// `a b or c` builds `a & b | c`, which `&` binding tighter than `|` reads as
/// `(a & b) | c`, the grouping `websearch_to_tsquery` gives it. An empty
/// group (consecutive `or`, one at the start or end) is dropped; an input
/// with no unit at all (only punctuation, or empty) builds the empty string,
/// which `to_tsquery('english', '')` accepts as the query with no terms,
/// same as today.
fn build_prefix_tsquery(text: &str) -> String {
    text_of_groups(&groups_of(text))
}

/// [`build_prefix_tsquery`] of the text these are the groups of.
fn text_of_groups(groups: &[Vec<Unit>]) -> String {
    groups
        .iter()
        .map(|units| {
            units
                .iter()
                .map(render_unit)
                .collect::<Vec<_>>()
                .join(" & ")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// The units of `text` ([`tokenize_query`]) in its groups, those between one `or` and
/// the next; none is empty.
fn groups_of(text: &str) -> Vec<Vec<Unit>> {
    let mut groups: Vec<Vec<Unit>> = vec![Vec::new()];
    for token in tokenize_query(text) {
        match token {
            Token::Or => groups.push(Vec::new()),
            Token::Unit(unit) => {
                if let Some(group) = groups.last_mut() {
                    group.push(unit);
                }
            }
        }
    }
    groups.retain(|units| !units.is_empty());
    groups
}

/// The query of `text`, whole ([`build_prefix_tsquery`]) and in the pieces an item and
/// its comments are searched by.
fn read_query(text: &str) -> entries::Asked {
    asked_for(&groups_of(text))
}

/// [`read_query`] of the text these are the groups of.
fn asked_for(groups: &[Vec<Unit>]) -> entries::Asked {
    let pieces = groups
        .iter()
        .map(|units| units.iter().map(|u| (piece_of(u), u.negate)).collect())
        .collect();
    entries::Asked::new(text_of_groups(groups), pieces)
}

/// What `unit` asks for or excludes, as `to_tsquery` text.
fn piece_of(unit: &Unit) -> String {
    render_unit(&Unit {
        negate: false,
        ..unit.clone()
    })
}

/// `groups` with the units alone that `keep` keeps, asked in the order they were typed.
fn only_units(mut groups: Vec<Vec<Unit>>, mut keep: impl FnMut(&Unit) -> bool) -> Vec<Vec<Unit>> {
    for units in &mut groups {
        units.retain(&mut keep);
    }
    groups.retain(|units| !units.is_empty());
    groups
}

/// Search service for full-text content search.
#[derive(Clone)]
pub struct SearchService {
    pool: PgPool,
    /// Where the search settings are read from, so a search costs no extra
    /// database round trip for them.
    cache: CacheLayer,
    /// The in memory query counter every recorded search adds to.
    analytics: Arc<SearchAnalytics>,
}

impl SearchService {
    /// Create a new search service, with an empty analytics aggregator.
    pub fn new(pool: PgPool, cache: CacheLayer) -> Self {
        let analytics = Arc::new(SearchAnalytics::new(pool.clone()));
        Self {
            pool,
            cache,
            analytics,
        }
    }

    /// The current search settings, read through the cache.
    pub async fn settings(&self) -> SearchSettings {
        SearchSettings::load(&self.pool, &self.cache).await
    }

    /// The search analytics aggregator.
    pub fn analytics(&self) -> &Arc<SearchAnalytics> {
        &self.analytics
    }

    /// Search as a person searching: [`search_unrecorded`](Self::search_unrecorded),
    /// then the query and its result total counted in search analytics.
    ///
    /// Counted once per search, on its first page: asking for page two of the
    /// same query is not another search. Counting is in memory and never waits
    /// on the database.
    pub async fn search(
        &self,
        query: &str,
        visibility: &SearchVisibility,
        limit: i64,
        offset: i64,
    ) -> Result<SearchResults> {
        self.search_filtered(query, visibility, &SearchFilter::default(), limit, offset)
            .await
    }

    /// [`search_filtered`](Self::search_filtered), and the types to offer beside the
    /// results ([`SearchResults::types`]): those [`filterable_types`](Self::filterable_types)
    /// names, read with them.
    pub async fn search_offering_types(
        &self,
        query: &str,
        visibility: &SearchVisibility,
        filter: &SearchFilter,
        limit: i64,
        offset: i64,
    ) -> Result<SearchResults> {
        let settings = self.settings().await;
        let results = self
            .search_with(&settings, query, visibility, filter, (limit, offset), true)
            .await?;
        self.count(&settings, query, offset, &results);
        Ok(results)
    }

    /// Count a search in the analytics, on its first page.
    fn count(&self, settings: &SearchSettings, query: &str, offset: i64, results: &SearchResults) {
        if offset == 0 {
            self.analytics
                .record(settings, query, u64::try_from(results.total).unwrap_or(0));
        }
    }

    /// `found` searched for again by what `visibility` shows, uncounted.
    pub(crate) async fn search_again(
        &self,
        found: &SearchResults,
        visibility: &SearchVisibility,
        filter: &SearchFilter,
    ) -> Result<SearchResults> {
        let settings = self.settings().await;
        let (page, offer) = ((found.limit, found.offset), found.types.is_some());
        self.search_with(&settings, &found.query, visibility, filter, page, offer)
            .await
    }

    /// [`search`](Self::search) narrowed and ordered by `filter` (B257).
    pub async fn search_filtered(
        &self,
        query: &str,
        visibility: &SearchVisibility,
        filter: &SearchFilter,
        limit: i64,
        offset: i64,
    ) -> Result<SearchResults> {
        let settings = self.settings().await;
        let results = self
            .search_with(&settings, query, visibility, filter, (limit, offset), false)
            .await?;
        self.count(&settings, query, offset, &results);
        Ok(results)
    }

    /// What `query` asks for. One with more words and phrases than a search takes is asked
    /// without those that are too common to be indexed, which ask for nothing; the database
    /// says which.
    async fn read(&self, query: &str) -> Result<(Vec<Vec<Unit>>, entries::Asked)> {
        let groups = groups_of(&crate::content::page_meta::text_of(query.trim()));
        let asked = asked_for(&groups);
        if !asked.is_too_long() {
            return Ok((groups, asked));
        }
        let indexed: std::collections::HashSet<String> = sqlx::query_scalar(
            "SELECT p FROM unnest($1::text[]) p WHERE numnode(to_tsquery('english', p)) > 0",
        )
        .bind(asked.pieces())
        .fetch_all(&self.pool)
        .await
        .context("failed to read the words of a search")?
        .into_iter()
        .collect();
        let groups = only_units(groups, |unit| indexed.contains(&piece_of(unit)));
        let asked = asked_for(&groups);
        Ok((groups, asked))
    }

    /// Whether `query` asks for more words and phrases than a search takes ([`MAX_WORDS`]).
    /// Nothing is found for such a query: the caller refuses it and says so.
    pub async fn has_too_many_words(&self, query: &str) -> bool {
        match self.read(query).await {
            Ok((_, asked)) => asked.is_too_long(),
            // The search fails for the same reason, and says it.
            Err(e) => {
                tracing::warn!(error = %e, "the words of a search could not be counted");
                false
            }
        }
    }

    /// [`Self::read`] of a question, which is never refused: of a long one the first
    /// words and phrases, as many as a search takes.
    async fn read_question(&self, question: &str) -> Result<entries::Asked> {
        let (groups, asked) = self.read(question).await?;
        if !asked.is_too_long() {
            return Ok(asked);
        }
        let mut first = std::collections::HashSet::new();
        Ok(asked_for(&only_units(groups, |unit| {
            let piece = piece_of(unit);
            first.contains(&piece) || (first.len() < MAX_WORDS && first.insert(piece))
        })))
    }

    /// The first `limit` items found for a question someone asked the chat, uncounted: for
    /// its first words where it has more than a search takes. Those of a lower rank than
    /// `min_rank` are left out, but for an item whose comments say a word asked for:
    /// what they say is worth little in a rank, whatever they say.
    pub async fn search_for_question(
        &self,
        question: &str,
        visibility: &SearchVisibility,
        limit: i64,
        min_rank: f32,
    ) -> Result<SearchResults> {
        let asked = self.read_question(question).await?;
        let settings = self.settings().await;
        let filter = SearchFilter::default();
        let mut found = self
            .search_asked(
                &settings,
                question,
                &asked,
                visibility,
                &filter,
                (limit, 0),
                false,
            )
            .await?;
        let low: Vec<Uuid> = (found.results.iter())
            .filter(|r| r.rank < min_rank)
            .map(|r| r.id)
            .collect();
        if low.is_empty() {
            return Ok(found);
        }
        // Without an answer those of the rank asked for are still right.
        let said = match self.said_in_comments(&asked, visibility, &low).await {
            Ok(said) => said,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "failed to read what comments say of a question");
                Vec::new()
            }
        };
        found
            .results
            .retain(|r| r.rank >= min_rank || said.contains(&r.id));
        Ok(found)
    }

    /// Those of `items` of which a comment that `visibility` lets be read says a word of
    /// `asked`.
    async fn said_in_comments(
        &self,
        asked: &entries::Asked,
        visibility: &SearchVisibility,
        items: &[Uuid],
    ) -> Result<Vec<Uuid>> {
        let CommentsRead::Without(hidden) = &visibility.comments else {
            return Ok(Vec::new());
        };
        if visibility.titles_only {
            return Ok(Vec::new());
        }
        // Built from compile-time constants and names that are escaped: no raw input.
        let statement = AssertSqlSafe(asked.said_in_comments(hidden, "$2::uuid[]", &|at| {
            format!("to_tsquery('english', ($1::text[])[{}])", at + 1)
        }));
        let mut tx = timed(&self.pool).await?;
        let said = sqlx::query_scalar(statement)
            .persistent(false)
            .bind(asked.texts())
            .bind(items)
            .fetch_all(&mut *tx)
            .await
            .map_err(given_up)
            .context("failed to read which items are found by their comments")?;
        tx.commit().await.context("failed to end a search")?;
        Ok(said)
    }

    /// Search without counting it: for callers that are not a person typing a
    /// query (retrieval for the AI chat, the MCP tool, tests).
    pub async fn search_unrecorded(
        &self,
        query: &str,
        visibility: &SearchVisibility,
        limit: i64,
        offset: i64,
    ) -> Result<SearchResults> {
        self.search_unrecorded_filtered(query, visibility, &SearchFilter::default(), limit, offset)
            .await
    }

    /// [`search_unrecorded`](Self::search_unrecorded) narrowed and ordered by
    /// `filter` (B257): what the plugin host call searches with.
    pub async fn search_unrecorded_filtered(
        &self,
        query: &str,
        visibility: &SearchVisibility,
        filter: &SearchFilter,
        limit: i64,
        offset: i64,
    ) -> Result<SearchResults> {
        let settings = self.settings().await;
        self.search_with(&settings, query, visibility, filter, (limit, offset), false)
            .await
    }

    /// The names in `types` that are content types of this site, in the order
    /// given and without repeats (B257). A name the site does not have is
    /// dropped here, so a filter never turns an unknown type into an error or
    /// an empty page, wherever in the list it stands. A failed lookup is an
    /// error, never an empty answer: an empty list means "every type" to the
    /// search statements.
    pub async fn known_types(&self, types: &[String]) -> Result<Vec<String>> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        // The site's own types are few; intersecting in memory keeps the
        // statement independent of how long the request's list is.
        let site: std::collections::HashSet<String> =
            sqlx::query_scalar("SELECT type FROM item_types_of($1)")
                .bind(crate::tenant_scope::write_tenant())
                .fetch_all(&self.pool)
                .await
                .context("failed to list content types")?
                .into_iter()
                .collect();
        let mut seen = std::collections::HashSet::new();
        Ok(types
            .iter()
            .filter(|name| site.contains(*name) && seen.insert(name.as_str()))
            .cloned()
            .collect())
    }

    /// The content types the search form offers a viewer (B257): the types of
    /// the items this query finds for them, under the same predicate the count
    /// and the page use (stage, status, group, site and plugin rules), so a
    /// type with nothing the viewer may see is never named. No statement runs
    /// for an empty query.
    pub async fn filterable_types(
        &self,
        query: &str,
        visibility: &SearchVisibility,
    ) -> Result<Vec<String>> {
        let query_clean = query.trim();
        if query_clean.is_empty() {
            return Ok(Vec::new());
        }
        let (_, asked) = self.read(query_clean).await?;
        let correction = visibility
            .plugin_correction(&self.pool, &asked, &SearchFilter::default())
            .await?;
        let matching = visibility.matching(&asked);
        let predicate = visibility.predicate_with(&matching, &correction, 4, 5);
        let mut types = sqlx::query_scalar::<_, String>(
            // Built from the access predicate, whose names and ids the query
            // builder escaped: no raw input.
            AssertSqlSafe(format!(
                "SELECT DISTINCT type FROM item WHERE ({predicate}) ORDER BY type"
            )),
        )
        .persistent(false)
        .bind(asked.texts())
        .bind(visibility.stage_ids.as_slice())
        .bind(visibility.own_unpublished_author);
        if !correction.is_empty() {
            types = types.bind(&correction.denied).bind(&correction.granted);
        }
        let mut tx = timed(&self.pool).await?;
        let types = types
            .fetch_all(&mut *tx)
            .await
            .map_err(given_up)
            .context("failed to list searchable types")?;
        tx.commit().await.context("failed to end a search")?;
        Ok(types)
    }

    /// Search for items matching the query.
    ///
    /// Uses PostgreSQL full-text search with ts_rank for relevance scoring,
    /// multiplied by the item type's boost from [`SearchSettings::type_boosts`]
    /// (1.0 for a type not listed). The boosts are bound as two parallel arrays
    /// and joined in the same query, never one query per type.
    ///
    /// `visibility` is the one statement of what the viewer may be shown
    /// (B248, [`crate::content::ItemService::search_visibility`]): the count
    /// and the page are of the same rows, found once, so they agree by construction
    /// and `total` can never count a row the page does not show. With `offer` the types
    /// of what was found come with them.
    async fn search_with(
        &self,
        settings: &SearchSettings,
        query: &str,
        visibility: &SearchVisibility,
        filter: &SearchFilter,
        (limit, offset): (i64, i64),
        offer: bool,
    ) -> Result<SearchResults> {
        let (_, asked) = self.read(query).await?;
        if asked.is_too_long() {
            anyhow::bail!("{}", too_many_words_told());
        }
        let page = (limit, offset);
        self.search_asked(settings, query, &asked, visibility, filter, page, offer)
            .await
    }

    /// [`Self::search_with`] for what was read of `query`.
    #[allow(clippy::too_many_arguments)] // What a search is, and what was read of it.
    async fn search_asked(
        &self,
        settings: &SearchSettings,
        query: &str,
        asked: &entries::Asked,
        visibility: &SearchVisibility,
        filter: &SearchFilter,
        (limit, offset): (i64, i64),
        offer: bool,
    ) -> Result<SearchResults> {
        let query_clean = query.trim();
        if query_clean.is_empty() {
            return Ok(SearchResults {
                query: query.to_string(),
                results: vec![],
                total: 0,
                offset,
                limit,
                no_terms: false,
                types: offer.then(Vec::new),
            });
        }

        // The visitor's words are parsed the way `websearch_to_tsquery` reads
        // them: every word must match, "a quoted phrase" matches as a phrase,
        // `or` between words matches either and a leading `-` excludes a
        // word, which is the syntax Drupal's search taught visitors. Parsing
        // never fails: `&`, `<b>`, quotes and apostrophes read as punctuation,
        // where the hand-built `to_tsquery` text this replaced before B160
        // (each word with `:*` appended, pasted straight into tsquery syntax)
        // answered 500 on `noank & mystic`.
        //
        // Markup in the query is read as the indexed text is: the document
        // parser skips a tag, but reading the query as `websearch_to_tsquery`
        // syntax would read `<b>` as the word `b` and require it next to the
        // one after, so the query's text is taken first, with the extractor
        // the snippet uses.
        //
        // [`build_prefix_tsquery`] then turns that text into `to_tsquery`
        // syntax itself, every lexeme quoted as a tsquery literal rather than
        // parsed as syntax, with `:*` appended to a bare word: the one piece
        // `websearch_to_tsquery` cannot do, a typed word matching as a prefix
        // (`kernel` finds `kerneltrap`), which is what Drupal's search did
        // before this file used `websearch_to_tsquery` at all (B307).
        debug!(query = %query_clean, ?asked, "executing search");

        let (boost_types, boost_values) = settings.type_boost_arrays();
        let limited = site_limits::limited_types(&self.pool).await?;
        let statement = |correction: &PluginCorrection, every_type: bool| {
            visibility.search_sql(asked, filter, &limited, correction, every_type)
        };
        let ask =
            async |correction: &PluginCorrection, every_type: bool| -> Result<Vec<FoundRow>> {
                // Built from compile-time constants and the access predicate, whose names and
                // ids the query builder escaped: no raw input.
                let statement = AssertSqlSafe(statement(correction, every_type));
                let mut search = sqlx::query_as::<_, FoundRow>(statement)
                    .persistent(false)
                    .bind(asked.texts())
                    .bind(visibility.stage_ids.as_slice())
                    .bind(visibility.own_unpublished_author)
                    .bind(limit)
                    .bind(offset)
                    .bind(&boost_types)
                    .bind(&boost_values)
                    .bind(&filter.types)
                    .bind(filter.item_ids.as_deref());
                if !correction.is_empty() {
                    search = search.bind(&correction.denied).bind(&correction.granted);
                }
                let mut tx = timed(&self.pool).await?;
                let rows = search
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(given_up)
                    .context("failed to search")?;
                tx.commit().await.context("failed to end a search")?;
                Ok(rows)
            };
        // The rows a plugin may decide come with what is found. Mostly there are none, and
        // this is the answer. Otherwise the plugins are asked, and what they change goes
        // into the statement, so that the total counts exactly the rows the pages show.
        let mut rows = ask(&PluginCorrection::default(), offer).await?;
        let undecided = rows.first_mut().and_then(|row| row.undecided.take());
        // The plugins are asked about no more rows than the filter leaves, so the types
        // before one is chosen are then a question of their own.
        let offered_apart = offer && undecided.is_some() && !filter.types.is_empty();
        if let Some(ids) = undecided {
            let correction = visibility.judged(&self.pool, ids).await?;
            if !correction.is_empty() {
                rows = ask(&correction, offer && !offered_apart).await?;
            }
        }
        let first = rows.first().context("a search answered nothing")?;
        let (total, terms) = (first.total, first.terms);
        let types = if offered_apart {
            Some(self.filterable_types(query, visibility).await?)
        } else {
            first.types.clone()
        };
        let results: Vec<SearchResult> = rows
            .into_iter()
            .filter_map(|row| row.result.result())
            .collect();

        debug!(
            query = %query_clean,
            total = %total,
            returned = %results.len(),
            "search completed"
        );

        Ok(SearchResults {
            query: query.to_string(),
            results,
            total,
            offset,
            limit,
            no_terms: terms == 0,
            types,
        })
    }

    /// Give a field of the content type `bundle` a search weight (A-D) on the
    /// request's site ([`weights::set`]), whose items follow at the next cron run.
    /// Whether that changed the site's set.
    pub async fn configure_field(
        &self,
        bundle: &str,
        field_name: &str,
        weight: char,
    ) -> Result<bool> {
        if !['A', 'B', 'C', 'D'].contains(&weight) {
            anyhow::bail!("weight must be A, B, C, or D");
        }
        if field_name.is_empty() {
            anyhow::bail!("a weight needs a field");
        }
        let site = crate::tenant_scope::write_tenant();
        let changed = weights::set(&self.pool, site, bundle, field_name, weight).await?;
        debug!(bundle = %bundle, field = %field_name, weight = %weight, "search field configured");
        Ok(changed)
    }

    /// Take a field's search weight away on the request's site, a shipped one
    /// too ([`weights::remove`]). Whether there was one.
    pub async fn remove_field_config(&self, bundle: &str, field_name: &str) -> Result<bool> {
        let site = crate::tenant_scope::write_tenant();
        weights::remove(&self.pool, site, bundle, field_name).await
    }

    /// The search weights the request's site reads for `bundle`, by field.
    pub async fn list_field_configs(&self, bundle: &str) -> Result<Vec<FieldConfig>> {
        weights::list(&self.pool, crate::tenant_scope::write_tenant(), bundle).await
    }

    /// Reindex a single item (useful after bulk field config changes).
    ///
    /// Recomputes the vector with `item_search_vector`, the function the
    /// `trg_item_search` trigger calls. Touching `changed`, which this used to
    /// do, never fired that trigger (it runs on `title`, `fields` and `type`
    /// only), so a reindex left the vector as it was.
    pub async fn reindex_item(&self, item_id: Uuid) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE item
            SET search_vector = item_search_vector(id, type, title, fields, tenant_id)
            WHERE id = $1
            "#,
        )
        .bind(item_id)
        .execute(&self.pool)
        .await
        .context("failed to reindex item")?;
        crate::cache::generation::bump(crate::cache::generation::CacheKind::Items);

        Ok(())
    }

    /// Reindex the items of the request's site's type `item_type`, as
    /// [`Self::reindex_item`] does one: what a change to the type or to its search
    /// weights needs, which no other site's items follow.
    pub async fn reindex_own_type(&self, item_type: &str) -> Result<u64> {
        reindex_type(&self.pool, crate::tenant_scope::write_tenant(), item_type).await
    }
}

/// A transaction whose statements are given up after [`STATEMENT_TIMEOUT`]. They are not
/// compiled (`jit`): PostgreSQL guesses a high cost for a search of comments, and
/// compiling one took 0.3 to 0.8 seconds, where a rare word is found in milliseconds.
async fn timed(pool: &PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool.begin().await.context("failed to begin a search")?;
    sqlx::query("SELECT set_config('statement_timeout', $1, true), set_config('jit', 'off', true)")
        .bind(STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await
        .context("failed to limit a search")?;
    Ok(tx)
}

/// `error` of a statement, as [`SearchTimedOut`] when the database gave it up.
fn given_up(error: sqlx::Error) -> anyhow::Error {
    let canceled = error.as_database_error().and_then(|e| e.code());
    if canceled.as_deref() == Some("57014") {
        return SearchTimedOut.into();
    }
    error.into()
}

/// Build the search vectors of the items of `site`'s type `item_type` again and
/// queue them for the static index.
pub(crate) async fn reindex_type(pool: &PgPool, site: Uuid, item_type: &str) -> Result<u64> {
    let mut tx = pool.begin().await.context("failed to begin")?;
    let count = reindex_type_in(&mut tx, site, item_type).await?;
    tx.commit().await.context("failed to commit the reindex")?;
    reindexed(site);
    Ok(count)
}

/// Tell every server that search answers `site` another way, once a reindex
/// committed: its cached items and its cached search pages go.
pub(crate) fn reindexed(site: Uuid) {
    crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Items, site);
    crate::edge_cache::purge([crate::edge_cache::tags::search_tag(site)]);
}

/// What the change of a type from `before` to `after` does to the search vectors of the
/// items of `site`, in the transaction of the change: the comments that hold a field
/// that changed are noted and searched as the type says now, and the items of any other kind are reindexed
/// when the type says something else of their words. Whether any was; the caller says so
/// ([`reindexed`]) once it committed.
pub(crate) async fn type_changed_in(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    before: &crate::models::ItemType,
    after: &crate::models::ItemType,
) -> Result<bool> {
    if after.kind == crate::content::kind::COMMENT_KIND {
        return entries::fields_changed(conn, site, &after.type_name).await;
    }
    if before.indexed_as(after) {
        return Ok(false);
    }
    reindex_type_in(conn, site, &after.type_name).await?;
    Ok(true)
}

/// [`reindex_type`] in the caller's transaction, for a change to the type that
/// no search may see without it. The caller says so ([`reindexed`]) once it
/// committed.
pub(crate) async fn reindex_type_in(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    item_type: &str,
) -> Result<u64> {
    let result = sqlx::query(
        r#"
        UPDATE item
        SET search_vector = item_search_vector(id, type, title, fields, tenant_id)
        WHERE type = $1 AND tenant_id = $2
        "#,
    )
    .bind(item_type)
    .bind(site)
    .execute(&mut *conn)
    .await
    .context("failed to reindex bundle")?;
    // And the static index: every page of the type is rebuilt from the item.
    crate::search::index_queue::enqueue_type(&mut *conn, Some(site), item_type, "reindex").await?;

    debug!(bundle = %item_type, count = %result.rows_affected(), "bundle reindexed");
    Ok(result.rows_affected())
}

/// What the one statement of a search answers: what is true of all of it on every row,
/// and a result on each, or on none.
#[derive(sqlx::FromRow)]
struct FoundRow {
    total: i64,
    types: Option<Vec<String>>,
    terms: i32,
    /// The rows a plugin may decide ([`SearchVisibility::search_sql`]).
    undecided: Option<Vec<Uuid>>,
    #[sqlx(flatten)]
    result: SearchResultRow,
}

/// Internal row type for search results.
#[derive(sqlx::FromRow)]
struct SearchResultRow {
    id: Option<Uuid>,
    #[sqlx(rename = "type")]
    item_type: Option<String>,
    title: Option<String>,
    rank: Option<f32>,
    snippet: Option<String>,
    created: Option<i64>,
}

impl SearchResultRow {
    /// The result of the row, if it has one.
    fn result(self) -> Option<SearchResult> {
        let row = self;
        Some(SearchResult {
            id: row.id?,
            item_type: row.item_type?,
            title: row.title?,
            rank: row.rank?,
            // The one place a snippet is built: see [`snippet`].
            snippet: row.snippet.as_deref().map(snippet::render),
            created: row.created?,
        })
    }
}

/// Search field configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldConfig {
    pub field_name: String,
    pub weight: char,
}

impl std::fmt::Debug for SearchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchService").finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Without group rules the three statements are fixed strings (B298b):
    /// a site with no group types, or a viewer who bypasses them, runs one
    /// statement text per shape. Every viewer is shown content alone.
    #[test]
    fn without_group_rules_the_search_predicate_is_fixed_and_content_only() {
        let mut v = SearchVisibility::public(vec![Uuid::nil()]);
        assert_eq!(
            v.predicate(MATCHES),
            "item.search_vector @@ to_tsquery('english', ($1::text[])[1]) \
             AND kind = 0 AND status = 1 AND stage_id = ANY($2)"
        );
        v.own_unpublished_author = Some(Uuid::nil());
        assert_eq!(
            v.predicate(MATCHES),
            "item.search_vector @@ to_tsquery('english', ($1::text[])[1]) \
             AND kind = 0 AND (status = 1 OR author_id = $3) AND stage_id = ANY($2)"
        );
        v.admin_bypass = true;
        assert_eq!(
            v.predicate(MATCHES),
            "item.search_vector @@ to_tsquery('english', ($1::text[])[1]) \
             AND kind = 0 AND stage_id = ANY($2)"
        );
    }

    /// On titles alone every condition on the words is on the title, the stored
    /// vector narrows it, and an excluded word is never asked of that one.
    #[test]
    fn titles_alone_ask_the_stored_vector_for_no_excluded_word() {
        let mut v = SearchVisibility::public(vec![Uuid::nil()]);
        let asked = |text: &str| read_query(text);
        for text in ["cat", "-cat"] {
            let found = v.matching(&asked(text));
            assert!(found.contains("e.search_vector @@"), "{found}");
            assert!(found.contains("c.search_vector @@"), "{found}");
        }
        v.titles_only = true;
        let title = "to_tsvector('english', COALESCE(item.title, '')) \
                     @@ to_tsquery('english', ($1::text[])[1])";
        assert_eq!(v.matching(&asked("cat")), format!("{MATCHES} AND {title}"));
        assert_eq!(
            v.matching(&asked("cat -dog")),
            format!("item.search_vector <> ''::tsvector AND {title}")
        );
    }

    /// In a site's scope (hosted tenancy part 6) the whole predicate, the
    /// rows a plugin granted included, is limited to the site; outside one it
    /// is exactly the predicate.
    #[tokio::test]
    async fn in_a_site_scope_the_whole_predicate_is_limited_to_the_site() {
        let v = SearchVisibility::public(vec![Uuid::nil()]);
        let correction = PluginCorrection {
            granted: vec![Uuid::nil()],
            denied: vec![],
        };
        assert_eq!(
            v.predicate_with(MATCHES, &PluginCorrection::default(), 4, 5),
            v.predicate(MATCHES)
        );
        let tenant = Uuid::now_v7();
        let scope = crate::tenant_scope::Scope {
            tenant,
            network_host: false,
        };
        let (plain, corrected) = crate::tenant_scope::scope(scope, async {
            (
                v.predicate_with(MATCHES, &PluginCorrection::default(), 4, 5),
                v.predicate_with(MATCHES, &correction, 4, 5),
            )
        })
        .await;
        let filter = format!("item.tenant_id = '{tenant}'::uuid AND ");
        assert_eq!(plain, format!("{filter}({})", v.predicate(MATCHES)));
        assert!(
            corrected.starts_with(&format!("{filter}(((")) && corrected.ends_with("::uuid[]))"),
            "{corrected}"
        );
    }

    /// With group rules the group predicate is inside the statement, and a
    /// predicate that cannot admit an unpublished row is simply added to
    /// the status rule.
    #[test]
    fn group_rules_are_inside_the_search_predicate() {
        let mut v = SearchVisibility::public(vec![Uuid::nil()]);
        v.group = Some(crate::group::GroupPredicate::nothing());
        assert_eq!(
            v.predicate(MATCHES),
            "item.search_vector @@ to_tsquery('english', ($1::text[])[1]) \
             AND kind = 0 AND ((status = 1) AND FALSE) AND stage_id = ANY($2)"
        );
    }

    #[test]
    fn test_search_results_serde() {
        let results = SearchResults {
            query: "test".to_string(),
            results: vec![SearchResult {
                id: Uuid::now_v7(),
                item_type: "page".to_string(),
                title: "Test Page".to_string(),
                rank: 0.5,
                snippet: Some("<mark>Test</mark> content".to_string()),
                created: 0,
            }],
            total: 1,
            offset: 0,
            limit: 10,
            no_terms: false,
            types: None,
        };

        let json = serde_json::to_string(&results).unwrap();
        let parsed: SearchResults = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.query, "test");
        assert_eq!(parsed.total, 1);
    }

    #[test]
    fn test_field_config() {
        let config = FieldConfig {
            field_name: "body".to_string(),
            weight: 'B',
        };

        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("body"));
        assert!(json.contains("B"));
    }

    // build_prefix_tsquery: one unit test per kind of unit it builds.

    #[test]
    fn a_bare_word_gets_a_prefix_operator() {
        assert_eq!(build_prefix_tsquery("kernel"), "'kernel':*");
    }

    #[test]
    fn two_bare_words_are_anded() {
        assert_eq!(
            build_prefix_tsquery("kernel panic"),
            "'kernel':* & 'panic':*"
        );
    }

    #[test]
    fn a_quoted_phrase_has_no_prefix_operator_and_is_joined_by_followed_by() {
        assert_eq!(
            build_prefix_tsquery("\"mystic harbour\""),
            "'mystic' <-> 'harbour'"
        );
    }

    #[test]
    fn a_single_word_phrase_is_just_the_quoted_word() {
        assert_eq!(build_prefix_tsquery("\"kernel\""), "'kernel'");
    }

    #[test]
    fn an_unterminated_phrase_runs_to_the_end() {
        assert_eq!(
            build_prefix_tsquery("\"mystic harbour"),
            "'mystic' <-> 'harbour'"
        );
    }

    #[test]
    fn empty_quotes_hold_no_phrase() {
        assert_eq!(build_prefix_tsquery("\"\""), "");
    }

    #[test]
    fn a_leading_dash_negates_a_word() {
        assert_eq!(build_prefix_tsquery("-spam"), "!'spam':*");
    }

    #[test]
    fn a_dash_with_a_space_still_negates_the_next_word() {
        assert_eq!(build_prefix_tsquery("- spam"), "!'spam':*");
    }

    #[test]
    fn a_dash_negates_a_quoted_phrase_with_parens() {
        assert_eq!(
            build_prefix_tsquery("-\"mystic harbour\""),
            "!('mystic' <-> 'harbour')"
        );
    }

    #[test]
    fn a_dash_negates_a_one_word_phrase_without_parens() {
        assert_eq!(build_prefix_tsquery("-\"kernel\""), "!'kernel'");
    }

    #[test]
    fn a_lone_dash_excludes_nothing() {
        assert_eq!(build_prefix_tsquery("-"), "");
    }

    #[test]
    fn two_leading_dashes_cancel_back_to_a_plain_match() {
        // `websearch_to_tsquery('english', 'topic --spam')` reads each `-` as
        // its own negation: `!!'spam'`, a double negative that cancels back
        // to matching `spam`, not excluding it. `topic --spam` must still
        // require `spam`, as it did before B307.
        assert_eq!(build_prefix_tsquery("topic --spam"), "'topic':* & 'spam':*");
        assert_eq!(build_prefix_tsquery("- -spam"), "'spam':*");
    }

    #[test]
    fn three_leading_dashes_still_exclude() {
        assert_eq!(build_prefix_tsquery("---spam"), "!'spam':*");
    }

    #[test]
    fn or_between_words_builds_ored_groups_that_and_bind_their_own_words() {
        assert_eq!(
            build_prefix_tsquery("kernel trap or panic oops"),
            "'kernel':* & 'trap':* | 'panic':* & 'oops':*"
        );
    }

    #[test]
    fn or_is_case_insensitive() {
        assert_eq!(build_prefix_tsquery("a OR b"), "'a':* | 'b':*");
    }

    #[test]
    fn a_leading_or_trailing_or_has_no_empty_side() {
        assert_eq!(build_prefix_tsquery("or kernel"), "'kernel':*");
        assert_eq!(build_prefix_tsquery("kernel or"), "'kernel':*");
    }

    #[test]
    fn a_word_that_is_only_punctuation_is_dropped() {
        assert_eq!(build_prefix_tsquery("&"), "");
        assert_eq!(
            build_prefix_tsquery("noank & mystic"),
            "'noank':* & 'mystic':*"
        );
    }

    #[test]
    fn every_punctuation_character_from_b160_builds_the_text_as_a_quoted_literal() {
        // Every one of these is read as the text inside a quoted literal, never
        // as tsquery syntax, so none of it can make `to_tsquery` fail to parse.
        for (query, built) in [
            ("noank & mystic", "'noank':* & 'mystic':*"),
            ("<b>x</b>", "'<b>x</b>':*"),
            ("\"", ""),
            ("'", ""),
            ("kernel:*", "'kernel:*':*"),
            ("kernel!", "'kernel!':*"),
            ("(kernel)", "'(kernel)':*"),
            ("kernel's", "'kernel''s':*"),
            ("!@#$%^&*()", ""),
        ] {
            assert_eq!(build_prefix_tsquery(query), built, "{query:?}");
        }
    }

    #[test]
    fn or_inside_a_quoted_phrase_is_literal_text_not_the_keyword() {
        assert_eq!(
            build_prefix_tsquery("\"kernel or panic\""),
            "'kernel' <-> 'or' <-> 'panic'"
        );
    }

    #[test]
    fn a_unicode_word_is_kept_whole() {
        assert_eq!(build_prefix_tsquery("café"), "'café':*");
        assert_eq!(build_prefix_tsquery("北京"), "'北京':*");
    }

    #[test]
    fn a_single_quote_in_a_word_is_escaped_not_syntax() {
        assert_eq!(build_prefix_tsquery("o'brien"), "'o''brien':*");
    }

    #[test]
    fn an_empty_query_builds_an_empty_string() {
        assert_eq!(build_prefix_tsquery(""), "");
        assert_eq!(build_prefix_tsquery("   "), "");
    }

    #[test]
    fn a_very_long_query_does_not_panic() {
        let long = "kernel ".repeat(super::MAX_QUERY_LENGTH);
        let built = build_prefix_tsquery(&long);
        assert!(built.starts_with("'kernel':*"));
    }
}
