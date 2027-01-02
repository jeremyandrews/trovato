//! The sitemap's item chunks: `/sitemap-items-<n>.xml`.
//!
//! Items are listed newest change first, in chunks of [`SITEMAP_CHUNK`], each
//! read by one ranged query on `(changed DESC, id DESC)`, never by `OFFSET`.
//! Where a chunk starts comes from a boundary list: the key of every
//! `SITEMAP_CHUNK`th row, found by one walk over the index and kept in the
//! cache for [`BOUNDARY_LIFETIME_SECS`]. A chunk is the rows between its own
//! start key and the next chunk's, so a row written, deleted or edited while
//! the list is cached moves between chunks without showing up in two of them
//! when the chunks are read in order. Chunk 1 has no upper key, so a new row is
//! listed at once; when that makes chunk 1 one row too long its oldest row is
//! left out and the list is built again, at most once in
//! [`OVERFLOW_REBUILD_AFTER_SECS`], so a busy site does not walk its index for
//! every row it publishes.
//!
//! The walk applies the site, the stage, `status`, the kind (content alone) and
//! the type exclusions. The group rules, the per item exclusion and the
//! anonymous access pass act on the rows of one chunk, which may therefore
//! hold fewer than [`SITEMAP_CHUNK`] entries; a chunk never borrows from the
//! next.
//!
//! A translated item is one entry per language, so a chunk lists
//! [`chunk_size`] items to hold at most [`SITEMAP_CHUNK`] entries.

use std::collections::HashMap;

use axum::response::{IntoResponse, Response};
use sea_query::{Alias, Expr, Order, PostgresQueryBuilder, Query, SelectStatement, SimpleExpr};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::sitemap::render_url_entry;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::routes::helpers::{TranslationLink, build_hreflang_links};
use crate::state::AppState;

/// The most items one chunk lists.
pub const SITEMAP_CHUNK: usize = 50_000;

/// How many sitemap candidates are loaded and checked at a time when the
/// anonymous visitor lacks `access content` ([`sitemap_item_rows`]).
pub const SITEMAP_CHECK_CHUNK: usize = 1_000;

/// How long a boundary list is kept before the next request rebuilds it.
const BOUNDARY_LIFETIME_SECS: u64 = 3600;

/// How long a list of no chunks is kept: short, so a site's first items are
/// listed soon, but long enough that a site with nothing to list (or only
/// excluded types) does not walk its index on every request.
const EMPTY_BOUNDARY_LIFETIME_SECS: u64 = 60;

/// How old a boundary list must be before a full first chunk may discard it.
const OVERFLOW_REBUILD_AFTER_SECS: i64 = 600;

/// One rebuild of a boundary list at a time in this process, so requests that
/// find the list expired wait for one walk instead of each starting their own.
static REBUILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How many items a chunk lists: [`SITEMAP_CHUNK`] shared among the languages
/// an item can be listed in, so a chunk never holds more entries than the
/// protocol allows.
pub(super) fn chunk_size(state: &AppState) -> usize {
    items_per_chunk(state.known_languages().len())
}

fn items_per_chunk(languages: usize) -> usize {
    SITEMAP_CHUNK / languages.max(1)
}

/// Where each chunk starts, and when the walk that found out ran.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct BoundaryList {
    built: i64,
    starts: Vec<ChunkStart>,
}

/// The key of the newest row of a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkStart {
    /// The row's `changed`.
    pub changed: i64,
    /// The row's id, the tie breaker.
    pub id: Uuid,
}

/// What the item types leave out of the sitemap.
#[derive(Debug, Default)]
struct Exclusions {
    /// Types that list no pages (`settings.sitemap` or `settings.has_page` is false).
    types: Vec<String>,
    /// Per type, the boolean field that leaves a page out when it is set
    /// (`settings.sitemap_exclude_field`).
    fields: Vec<(String, String)>,
}

impl Exclusions {
    /// Read them from the item types: a handful of rows however large the
    /// site.
    async fn load(state: &AppState) -> anyhow::Result<Self> {
        let rows: Vec<(String, bool, Option<String>)> = sqlx::query_as(
            "SELECT type, coalesce(settings->'sitemap' = 'false'::jsonb OR settings->'has_page' = 'false'::jsonb, false), \
                    settings->>'sitemap_exclude_field' \
             FROM item_types_of($1) \
             WHERE settings->'sitemap' = 'false'::jsonb OR settings->'has_page' = 'false'::jsonb \
                OR coalesce(settings->>'sitemap_exclude_field', '') <> '' \
             ORDER BY type",
        )
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(state.db())
        .await?;
        let mut exclusions = Self::default();
        for (item_type, hidden, field) in rows {
            if hidden {
                exclusions.types.push(item_type);
            } else if let Some(field) = field.filter(|f| !f.is_empty()) {
                exclusions.fields.push((item_type, field));
            }
        }
        Ok(exclusions)
    }
}

/// The site's published Live content the walk and the chunks both read, with
/// the type exclusions, selecting `columns`.
fn candidates(exclusions: &Exclusions) -> SelectStatement {
    let col = |name: &str| Expr::col(Alias::new(name));
    let tenant = crate::tenant_scope::tenant().unwrap_or(DEFAULT_TENANT_ID);
    let mut query = Query::select();
    query
        .from(Alias::new("item"))
        .and_where(col("tenant_id").eq(tenant))
        .and_where(col("stage_id").eq(LIVE_STAGE_ID))
        .and_where(col("status").eq(1))
        // A literal in the statement, as `kind::listable_predicate` writes it.
        .and_where(col("kind").eq(SimpleExpr::Constant(
            crate::content::kind::CONTENT_CODE.into(),
        )));
    if !exclusions.types.is_empty() {
        query.and_where(col("type").is_not_in(exclusions.types.iter().cloned()));
    }
    query
}

/// The walk: the first row of every chunk, newest first. An index only scan,
/// since the index carries `type` for the exclusions.
fn boundary_sql(exclusions: &Exclusions, size: usize) -> String {
    let mut inner = candidates(exclusions);
    inner
        .column(Alias::new("changed"))
        .column(Alias::new("id"))
        .expr_as(
            Expr::cust("row_number() OVER (ORDER BY changed DESC, id DESC)"),
            Alias::new("rn"),
        );
    Query::select()
        .column(Alias::new("changed"))
        .column(Alias::new("id"))
        .from_subquery(inner, Alias::new("t"))
        .and_where(Expr::cust_with_values("(rn - 1) % $1 = 0", [size as i64]))
        .order_by(Alias::new("rn"), Order::Asc)
        .to_string(PostgresQueryBuilder)
}

/// One chunk: the rows from `start` (none for chunk 1) down to, not including,
/// `next`, at most `size` of them and one more to tell a list that is out of
/// date, with the group rules `group` and the per item exclusions.
fn chunk_sql(
    exclusions: &Exclusions,
    group: Option<&crate::group::GroupPredicate>,
    start: Option<&ChunkStart>,
    next: Option<&ChunkStart>,
    size: usize,
) -> String {
    let mut query = candidates(exclusions);
    query
        .column(Alias::new("id"))
        .column(Alias::new("changed"))
        .order_by(Alias::new("changed"), Order::Desc)
        .order_by(Alias::new("id"), Order::Desc)
        .limit(size as u64 + 1);
    if let Some(group) = group {
        query.and_where(group.expr());
    }
    for (item_type, field) in &exclusions.fields {
        query.and_where(Expr::cust_with_values(
            "NOT (type = $1 AND coalesce(coalesce(fields->$2->'value', fields->$2) = 'true'::jsonb, false))",
            [item_type.as_str(), field.as_str()],
        ));
    }
    if let Some(start) = start {
        query.and_where(Expr::cust_with_values(
            "(changed, id) <= ($1, $2)",
            [sea_query::Value::from(start.changed), start.id.into()],
        ));
    }
    if let Some(next) = next {
        query.and_where(Expr::cust_with_values(
            "(changed, id) > ($1, $2)",
            [sea_query::Value::from(next.changed), next.id.into()],
        ));
    }
    query.to_string(PostgresQueryBuilder)
}

/// The walk and one chunk's read of a site that leaves no type out, as a request
/// runs them: what `content_listing_plan_test` explains.
#[doc(hidden)]
pub fn plain_statements(
    start: Option<&ChunkStart>,
    next: Option<&ChunkStart>,
    size: usize,
) -> (String, String) {
    let every_type = Exclusions::default();
    (
        boundary_sql(&every_type, size),
        chunk_sql(&every_type, None, start, next, size),
    )
}

/// The cache entry of the boundary list for chunks of `size`.
fn boundary_key(exclusions: &Exclusions, size: usize) -> String {
    crate::cache::CacheLayer::tenant_stage_key(
        &format!("sitemap:items:{size}:{}", exclusions.types.join(",")),
        crate::tenant_scope::tenant(),
        Some(LIVE_STAGE_ID),
    )
}

/// The start of every chunk of `size`, read from the cache or walked and
/// cached. Keyed by the type exclusions the walk applied, so changing one
/// takes effect at once.
async fn boundaries(
    state: &AppState,
    exclusions: &Exclusions,
    size: usize,
) -> anyhow::Result<BoundaryList> {
    let key = boundary_key(exclusions, size);
    let read = || async {
        let cached = state.cache().get(&key).await?;
        serde_json::from_str::<BoundaryList>(&cached).ok()
    };
    if let Some(list) = read().await {
        return Ok(list);
    }
    let _rebuild = REBUILD.lock().await;
    // A request that held the lock first may have built it.
    if let Some(list) = read().await {
        return Ok(list);
    }
    // A fixed shape whose values the query builder escaped.
    let rows: Vec<(i64, Uuid)> =
        sqlx::query_as(sqlx::AssertSqlSafe(boundary_sql(exclusions, size)))
            .fetch_all(state.db())
            .await?;
    let list = BoundaryList {
        built: chrono::Utc::now().timestamp(),
        starts: rows
            .into_iter()
            .map(|(changed, id)| ChunkStart { changed, id })
            .collect(),
    };
    let lifetime = if list.starts.is_empty() {
        EMPTY_BOUNDARY_LIFETIME_SECS
    } else {
        BOUNDARY_LIFETIME_SECS
    };
    state
        .cache()
        .set(&key, &serde_json::to_string(&list)?, lifetime, &[])
        .await;
    Ok(list)
}

/// The start of every chunk of `size` items, for the index.
pub(super) async fn chunk_starts(state: &AppState, size: usize) -> anyhow::Result<Vec<ChunkStart>> {
    Ok(boundaries(state, &Exclusions::load(state).await?, size)
        .await?
        .starts)
}

/// Row type for the chunk query.
#[derive(sqlx::FromRow)]
struct SitemapRow {
    id: Uuid,
    changed: i64,
}

/// Chunk `n` (from 1) of `size` items as `(id, changed)`, newest change
/// first: the published Live items `anonymous` may view. `None` past the last
/// chunk.
///
/// Group rules (B298b) are in the query: a private group's content, or
/// content its group shows only to members, is never fetched. For an
/// ungrouped published Live item the item check answers from `access
/// content` alone (its published fast path, which no plugin can deny), so
/// when the anonymous role holds it the query is the whole answer. When it
/// does not, the chunk's rows go through the item check as the anonymous
/// visitor, `check` items at a time ([`ItemService::access_batch`], the
/// decision of a single check in a fixed number of statements a chunk), so
/// the sitemap never names an address the visitor would be refused.
///
/// [`ItemService::access_batch`]: crate::content::ItemService::access_batch
async fn chunk_rows(
    state: &AppState,
    anonymous: &crate::tap::UserContext,
    n: usize,
    size: usize,
    check: usize,
) -> anyhow::Result<Option<Vec<(Uuid, i64)>>> {
    let exclusions = Exclusions::load(state).await?;
    let list = boundaries(state, &exclusions, size).await?;
    let Some(start) = n.checked_sub(1).and_then(|i| list.starts.get(i)) else {
        return Ok(None);
    };
    let group = state.items().listing_group_predicate(anonymous, None).await;
    let sql = chunk_sql(
        &exclusions,
        group.as_ref(),
        (n > 1).then_some(start),
        list.starts.get(n),
        size,
    );
    // A fixed shape whose values the query builder escaped.
    let mut rows = sqlx::query_as::<_, SitemapRow>(sqlx::AssertSqlSafe(sql))
        .fetch_all(state.db())
        .await?;
    // One row more than a chunk holds means a row was written since the list
    // was built: serve the chunk, and have the list built again once it is old
    // enough that doing so is not a walk for every write.
    if rows.len() > size {
        rows.truncate(size);
        if chrono::Utc::now().timestamp() - list.built >= OVERFLOW_REBUILD_AFTER_SECS {
            state
                .cache()
                .invalidate(&boundary_key(&exclusions, size))
                .await;
        }
    }
    if anonymous.can("access content") {
        return Ok(Some(rows.into_iter().map(|r| (r.id, r.changed)).collect()));
    }
    let mut visible: Vec<(Uuid, i64)> = Vec::new();
    for rows in rows.chunks(check.max(1)) {
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let items = crate::models::Item::find_by_ids(state.db(), &ids).await?;
        let allowed = state.items().access_batch(&items, "view", anonymous).await;
        let allowed: std::collections::HashSet<Uuid> = items
            .iter()
            .zip(allowed)
            .filter_map(|(item, allowed)| allowed.then_some(item.id))
            .collect();
        visible.extend(
            rows.iter()
                .filter(|r| allowed.contains(&r.id))
                .map(|r| (r.id, r.changed)),
        );
    }
    Ok(Some(visible))
}

/// Every item the sitemap lists, chunk after chunk, as `(id, changed)`.
#[doc(hidden)]
pub async fn sitemap_item_rows(
    state: &AppState,
    anonymous: &crate::tap::UserContext,
) -> anyhow::Result<Vec<(Uuid, i64)>> {
    sitemap_item_rows_in_chunks(state, anonymous, SITEMAP_CHECK_CHUNK).await
}

/// [`sitemap_item_rows`], checking `check` candidates at a time (at least
/// one), so a test can cross a check boundary with a few items.
#[doc(hidden)]
pub async fn sitemap_item_rows_in_chunks(
    state: &AppState,
    anonymous: &crate::tap::UserContext,
    check: usize,
) -> anyhow::Result<Vec<(Uuid, i64)>> {
    let mut all = Vec::new();
    let mut n = 1;
    while let Some(rows) = chunk_rows(state, anonymous, n, chunk_size(state), check).await? {
        all.extend(rows);
        n += 1;
    }
    Ok(all)
}

/// Row type for URL alias lookup.
#[derive(sqlx::FromRow)]
struct AliasRow {
    source: String,
    alias: String,
}

/// Row type for the translation-existence lookup.
#[derive(sqlx::FromRow)]
struct TranslationRow {
    item_id: Uuid,
    language: String,
}

/// The item the front page setting names, from `/item/<uuid>` or an alias of
/// it on this site, `None` when the front page is anything else or unset.
async fn front_page_item(state: &AppState) -> Option<Uuid> {
    let site = crate::tenant_scope::site_host_tenant();
    let path = state.front_page().path(state.db(), site).await?;
    // A configured path may carry a query string or a fragment, which the
    // front page keeps for the request and the lookup must not see.
    let path = path.trim();
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let source = if path.starts_with("/item/") {
        path.to_string()
    } else {
        sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
            "SELECT source FROM url_alias WHERE alias = $1 AND stage_id = $2/*TENANT*/ \
             ORDER BY CASE WHEN language = $3 THEN 0 WHEN language = 'en' THEN 1 ELSE 2 END, \
             created DESC, id DESC LIMIT 1",
        )))
        .bind(path)
        .bind(LIVE_STAGE_ID)
        .bind(state.default_language().to_string())
        .fetch_optional(state.db())
        .await
        .ok()
        .flatten()?
    };
    source.strip_prefix("/item/")?.parse().ok()
}

/// Chunk `n` of `size` items as a `<urlset>`, 404 past the last chunk.
#[doc(hidden)]
pub async fn chunk_xml(state: &AppState, n: usize, size: usize) -> Response {
    let size = size.max(1);
    let anonymous = crate::routes::helpers::anonymous_user_context(state).await;
    let items = match chunk_rows(state, &anonymous, n, size, SITEMAP_CHECK_CHUNK).await {
        Ok(Some(rows)) => rows,
        Ok(None) => return axum::http::StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to query items for sitemap");
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Sitemap generation failed",
            )
                .into_response();
        }
    };

    // The aliases and translations of this chunk's items alone, so a request
    // reads a chunk's worth however large the site. The site's own aliases
    // only (hosted tenancy part 5): another site's alias of the same path
    // must not name this site's page.
    let sources: Vec<String> = items.iter().map(|(id, _)| format!("/item/{id}")).collect();
    let aliases: HashMap<String, String> = match sqlx::query_as::<_, AliasRow>(
        sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
            "SELECT source, alias FROM url_alias WHERE source = ANY($1) AND stage_id = $2/*TENANT*/",
        )),
    )
    .bind(&sources)
    .bind(LIVE_STAGE_ID)
    .fetch_all(state.db())
    .await
    {
        Ok(rows) => rows.into_iter().map(|r| (r.source, r.alias)).collect(),
        Err(_) => HashMap::new(),
    };

    let item_ids: Vec<Uuid> = items.iter().map(|(id, _)| *id).collect();
    let mut translated: HashMap<Uuid, Vec<String>> = HashMap::new();
    match sqlx::query_as::<_, TranslationRow>(
        "SELECT host_id AS item_id, language FROM item \
         WHERE host_id = ANY($1) AND kind = 8 AND status = 1 ORDER BY host_id, language",
    )
    .bind(&item_ids)
    .fetch_all(state.db())
    .await
    {
        Ok(rows) => {
            for row in rows {
                translated
                    .entry(row.item_id)
                    .or_default()
                    .push(row.language);
            }
        }
        Err(e) => {
            // A sitemap of default-language addresses is worth serving; one that
            // 500s because the translation table was unreadable is not.
            tracing::warn!(error = %e, "failed to load translations for sitemap, omitting alternates");
        }
    }

    // The site's own address (hosted tenancy part 5), `SITE_URL` on a single
    // site; never the request's `Host`.
    let base_url = state.base_url();
    let base_url = base_url.as_ref();
    let default_language = &state.default_language();
    // The default language's own prefix, on a site that prefixes it (B161).
    let default_prefix = state.languages().prefix(default_language);

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(
        "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" \
         xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n",
    );

    // The front page item is listed once, as the base URL (`/`), never under
    // its item path or alias: that is the address a visitor and a crawler use.
    let front = front_page_item(state).await;

    for (id, changed) in &items {
        let source = format!("/item/{id}");
        let canonical_path = if front == Some(*id) {
            "/".to_string()
        } else {
            aliases.get(&source).cloned().unwrap_or(source)
        };
        let lastmod = super::sitemap::lastmod(*changed);

        // The same shape `routes::helpers::available_translations` builds: the
        // canonical address in the default language, then that address behind a
        // `/{lang}` prefix for every other language the item exists in and the
        // site still configures.
        let mut translations = vec![TranslationLink {
            language: default_language.to_string(),
            path: format!("{default_prefix}{canonical_path}"),
        }];
        for language in translated.get(id).into_iter().flatten() {
            if language == default_language || !state.known_languages().contains(language) {
                continue;
            }
            translations.push(TranslationLink {
                path: format!("/{language}{canonical_path}"),
                language: language.clone(),
            });
        }

        // One entry per address, each carrying the whole alternate set. A page in
        // one language gets no alternates at all.
        let alternates = if translations.len() > 1 {
            build_hreflang_links(&translations, default_language)
        } else {
            Vec::new()
        };
        for translation in &translations {
            xml.push_str(&render_url_entry(
                base_url,
                &translation.path,
                &lastmod,
                &alternates,
            ));
        }
    }

    xml.push_str("</urlset>");
    super::sitemap::xml_response(xml)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn start(changed: i64) -> ChunkStart {
        ChunkStart {
            changed,
            id: Uuid::nil(),
        }
    }

    /// A chunk is a keyed range with a limit, never an offset.
    #[test]
    fn a_chunk_is_a_ranged_query_with_a_limit() {
        let sql = chunk_sql(
            &Exclusions::default(),
            None,
            Some(&start(20)),
            Some(&start(10)),
            3,
        );
        assert!(sql.contains("(changed, id) <= (20,"), "{sql}");
        assert!(sql.contains("(changed, id) > (10,"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"changed\" DESC, \"id\" DESC"),
            "{sql}"
        );
        // One more than a chunk holds, to tell a list that is out of date.
        assert!(sql.contains("LIMIT 4"), "{sql}");
        assert!(!sql.contains("OFFSET"), "{sql}");
    }

    /// Every item is one entry per language at most, so a full chunk of any
    /// language count stays within the protocol's limit.
    #[test]
    fn a_full_chunk_of_translated_items_stays_within_the_protocol_limit() {
        for languages in 0..=40 {
            assert!(items_per_chunk(languages) * languages.max(1) <= SITEMAP_CHUNK);
        }
        assert_eq!(items_per_chunk(1), SITEMAP_CHUNK);
        assert_eq!(items_per_chunk(2), SITEMAP_CHUNK / 2);
    }

    /// Chunk 1 has no upper key, so a row written since the list was cached
    /// is not lost from the top.
    #[test]
    fn the_first_chunk_has_no_start_key() {
        let sql = chunk_sql(&Exclusions::default(), None, None, Some(&start(10)), 3);
        assert!(!sql.contains("<="), "{sql}");
    }

    /// The exclusions are values to the query builder: a field name with a
    /// quote cannot end the literal.
    #[test]
    fn the_exclusions_reach_the_query_as_escaped_values() {
        let exclusions = Exclusions {
            types: vec!["page".to_string()],
            fields: vec![("post".to_string(), "it's".to_string())],
        };
        let sql = chunk_sql(&exclusions, None, None, None, 3);
        assert!(sql.contains("\"type\" NOT IN ('page')"), "{sql}");
        assert!(
            sql.contains("fields->E'it\\'s'") || sql.contains("fields->'it''s'"),
            "{sql}"
        );
    }

    /// The walk selects every `size`th row, the first of each chunk.
    #[test]
    fn the_walk_selects_the_first_row_of_each_chunk() {
        let sql = boundary_sql(&Exclusions::default(), 50_000);
        assert!(sql.contains("(rn - 1) % 50000 = 0"), "{sql}");
        assert!(sql.contains("row_number() OVER (ORDER BY changed DESC, id DESC)"));
    }
}
