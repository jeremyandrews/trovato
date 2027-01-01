//! Pagefind search index: what goes in it, and the cron step that keeps it
//! current.
//!
//! The `pagefind_index_status` table (created by the `trovato_search` plugin)
//! says the site wants the index, and carries an operator's full rebuild
//! request ([`request_rebuild`]). Each cron run applies the change queue
//! (`search_index_queue`, which every writer of searchable content fills)
//! through the incremental updater in [`super::search_update`], and takes a
//! full build only when one is requested or an update's preconditions fail.
//! This module decides which items are searchable and renders each as the HTML
//! fragment Pagefind reads ([`indexable_documents`], [`render_fragment`]); the
//! index itself is built natively, through the page ledger, by
//! [`super::search_index`], and published into `PAGEFIND_OUTPUT_DIR`
//! (`./static/pagefind/` by default), which the kernel serves at
//! `/static/pagefind/`. No `pagefind` binary is involved.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgPool};
use tracing::{info, warn};
use uuid::Uuid;

use crate::content::ItemService;
use crate::content::page_meta::plain_text;
use crate::models::Item;
use crate::models::Role;
use crate::models::role::well_known::ANONYMOUS_ROLE_ID;
use crate::models::stage::LIVE_STAGE_ID;
use crate::plugin::field_guards;
use crate::routes::helpers::html_escape;
use crate::search::SearchSwitches;
use crate::tap::UserContext;

/// One item's contribution to the static index: the text and the meta values,
/// already decided.
///
/// Exposed (`#[doc(hidden)]`, re-exported from `cron`) so an integration test
/// can assert **which items and which text** without a Pagefind CLI on the
/// path. The module itself stays private; this type and
/// [`indexable_documents`] are the whole seam.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct IndexDocument {
    /// The item this document describes.
    pub id: Uuid,
    /// Its content type.
    pub item_type: String,
    /// Its title, which is a column and not a field.
    pub title: String,
    /// The Pagefind language key its page is indexed under: the item's
    /// language, lowercased, or the site's default language when the item has
    /// none (empty or `und`). Pagefind stems by it, and builds one index per
    /// language. Empty leaves the page with no `lang`, which Pagefind files
    /// under `unknown`.
    pub language: String,
    /// The URL the result card links to: the alias when there is one.
    pub url: String,
    /// The indexed fields that survived the seam, as plain text, heaviest
    /// first, each with the Pagefind weight its `search_field_config` letter
    /// maps to (D for a text field nobody configured).
    pub fields: Vec<IndexedField>,
    /// The body of every comment an anonymous visitor sees on the item, as
    /// plain text, in thread order. Indexed with the item: a match in a comment
    /// is a result for the item, never for the comment.
    pub comments: Vec<String>,
    /// The `description` meta value, likewise.
    pub description: String,
    /// The `location` meta value, likewise.
    pub location: String,
    /// The `event_dates` meta value, likewise.
    pub event_dates: String,
    /// The human-readable created date.
    pub created_display: String,
    /// What the `search_result` lens shows besides the title and the
    /// excerpt (`docs/design/display.md`, section 3), in its order: each
    /// field's name and its text as the lens's look writes it (the type's
    /// label, a date in the look's preset). The client draws them between
    /// the title and the query time excerpt. Text only, never markup.
    pub lens_meta: Vec<(String, String)>,
}

/// One field's text in the static index, at its weight.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct IndexedField {
    /// The field's machine name.
    pub name: String,
    /// Its `data-pagefind-weight` ([`pagefind_weight`] of its letter).
    pub weight: f32,
    /// Its text.
    pub text: String,
}

/// The `data-pagefind-weight` for a `search_field_config` letter.
///
/// The ratios of PostgreSQL's default `ts_rank` weights (A 1.0, B 0.4, C 0.2,
/// D 0.1), scaled so A is Pagefind's maximum of 10.0. The title is A, as in the
/// tsvector trigger, so both backends rank a title match above a field match by
/// the same factor. An unknown letter is D.
pub fn pagefind_weight(letter: char) -> f32 {
    match letter.to_ascii_uppercase() {
        'A' => 10.0,
        'B' => 4.0,
        'C' => 2.0,
        _ => 1.0,
    }
}

/// Row type for URL alias lookup.
#[derive(sqlx::FromRow)]
struct AliasRow {
    source: String,
    alias: String,
}

/// A search weight as one site reads it.
#[derive(sqlx::FromRow)]
struct FieldConfigRow {
    tenant_id: Uuid,
    item_type: String,
    field_name: String,
    weight: String,
}

/// A content type as one site reads it: its declared fields, and its whole
/// `settings` (for its search switches).
#[derive(sqlx::FromRow)]
struct TypeFieldsRow {
    tenant_id: Uuid,
    #[sqlx(rename = "type")]
    item_type: String,
    label: String,
    fields: Option<serde_json::Value>,
    settings: serde_json::Value,
}

/// An item the index may hold, with its site.
#[derive(sqlx::FromRow)]
struct Candidate {
    tenant_id: Uuid,
    #[sqlx(flatten)]
    item: Item,
}

/// What the index asks of a content type, read once per build.
struct IndexedType {
    switches: SearchSwitches,
    /// A type with no standalone page is left out of search entirely (B306),
    /// same as `include: false`.
    has_page: bool,
    label: String,
    definitions: Vec<trovato_sdk::types::FieldDefinition>,
    /// Its `search_result` lens, for the result metadata.
    result_lens: crate::display::lens::ResolvedLens,
    /// The fields that hold searchable text.
    text_fields: Vec<SearchableField>,
    /// The fields never indexed, so that a config-only entry (an admin can give
    /// any field name a search weight, not only a text one, the same gap
    /// `item_search_vector`'s own `field_kinds` closes) never indexes a phone
    /// number, nor a DateTime field, whose `value` is a wall clock time and not
    /// text to search.
    never: std::collections::HashSet<String>,
    /// The fields with a search weight of their own, and the weight.
    weights: Vec<(String, f32)>,
}

impl IndexedType {
    /// `row`, with the search weights `configured` for it on its site.
    fn of(row: TypeFieldsRow, configured: Option<&Vec<(String, f32)>>) -> Self {
        let definitions: Vec<trovato_sdk::types::FieldDefinition> = match row.fields {
            Some(serde_json::Value::Array(defs)) => defs
                .into_iter()
                .filter_map(|d| serde_json::from_value(d).ok())
                .collect(),
            _ => Vec::new(),
        };
        let never: std::collections::HashSet<String> = definitions
            .iter()
            .filter(|d| {
                !crate::search::is_text_field(&d.field_type) && never_indexed(&d.field_type)
            })
            .map(|d| d.field_name.clone())
            .collect();
        Self {
            switches: SearchSwitches::from_settings(&row.settings),
            has_page: row
                .settings
                .get("has_page")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true),
            result_lens: crate::display::store::resolve_for(
                row.tenant_id,
                &row.item_type,
                crate::display::lens::SEARCH_RESULT,
                &definitions,
            ),
            text_fields: definitions
                .iter()
                .filter(|d| crate::search::is_text_field(&d.field_type))
                .map(|d| SearchableField {
                    name: d.field_name.clone(),
                    kind: SearchFieldKind::of(&d.field_type, &d.settings),
                })
                .collect(),
            weights: configured
                .into_iter()
                .flatten()
                .filter(|(name, _)| !never.contains(name))
                .cloned()
                .collect(),
            label: row.label,
            never,
            definitions,
        }
    }
}

/// Ask for a **full** rebuild of the static index at the next cron run.
///
/// Ordinary writes do not call this: they queue the items they changed
/// ([`crate::search::index_queue`]) and cron rewrites only those items' part
/// of the index. This is for an operator, or a bulk change that would queue
/// most of the site anyway.
///
/// The flag lives in `trovato_search`'s own table, which does not exist on a
/// site that never installed the plugin, so the statement checks for the table
/// itself rather than failing. Best effort: a failure is logged.
pub async fn request_rebuild(pool: &PgPool) {
    let result = sqlx::query(
        "DO $$ BEGIN \
           IF to_regclass('pagefind_index_status') IS NOT NULL THEN \
             UPDATE pagefind_index_status SET rebuild_requested = true \
             WHERE id = 1 AND rebuild_requested = false; \
           END IF; \
         END $$",
    )
    .execute(pool)
    .await;
    if let Err(e) = result {
        warn!(error = %e, "failed to request a pagefind rebuild");
    }
}

/// The kernel's documents for the search index: [`indexable_documents_for`],
/// as the anonymous visitor.
pub struct ItemDocuments<'a> {
    /// The database.
    pub pool: &'a PgPool,
    /// The item service, for the access seam.
    pub items: &'a ItemService,
}

#[async_trait::async_trait]
impl super::search_update::DocumentSource for ItemDocuments<'_> {
    // Not an `async fn`: see `crate::shallow`.
    fn documents<'life0, 'life1, 'async_trait>(
        &'life0 self,
        ids: Option<&'life1 [Uuid]>,
    ) -> crate::shallow::Shallow<'async_trait, Result<Vec<IndexDocument>>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        crate::shallow::shallow(async move {
            let (documents, unanswered) =
                field_guards::noting_failures(indexable_documents_for(self.pool, self.items, ids))
                    .await;
            let documents = documents?;
            // Before the pages are published, so that no crash in between
            // leaves an index without its fields and nobody to say so.
            if self.items.field_guard_missing() {
                mark_incomplete(self.pool, 0).await?;
            } else if unanswered {
                mark_incomplete(self.pool, RETRY_UNANSWERED_SECS).await?;
            }
            Ok(documents)
        })
    }
}

/// Bring the static search index up to date, if the `trovato_search` plugin
/// is installed: a full build when one was requested (or nothing is live
/// yet), otherwise the queued items' updates, then compaction past
/// `compaction_percent` tombstones ([`super::search_update::run_index`]).
///
/// Returns `Ok(true)` if anything was published or drained, `Ok(false)` if
/// there was nothing to do (or the plugin's table does not exist), and `Err`
/// on failure, which is also recorded in `pagefind_index_status.last_error`.
/// `output_dir` is `PAGEFIND_OUTPUT_DIR`.
pub async fn maybe_rebuild_index(
    pool: &PgPool,
    output_dir: &Path,
    items: &ItemService,
    compaction_percent: f64,
) -> Result<bool> {
    let source = ItemDocuments { pool, items };
    let published = maybe_rebuild(
        pool,
        output_dir,
        &source,
        compaction_percent,
        Some(items.field_guard_missing()),
    )
    .await?;
    // What a search page finds, or in which order, may have changed, on every
    // site: the index is one for all of them (B644).
    if published {
        crate::edge_cache::purge_in(
            crate::edge_cache::PurgeScope::Network,
            [crate::edge_cache::tags::SEARCH],
        );
    }
    Ok(published)
}

/// [`maybe_rebuild_index`] over any document source.
///
/// A full rebuild request is cleared before the run, so a request made during
/// it is kept, and set again when the run did not do the build it asked for:
/// the run failed, or another publisher got in first. A request is then never
/// lost to an error; the next cron run tries again.
#[doc(hidden)]
pub async fn maybe_rebuild_index_with<S: super::search_update::DocumentSource>(
    pool: &PgPool,
    output_dir: &Path,
    source: &S,
    compaction_percent: f64,
) -> Result<bool> {
    maybe_rebuild(pool, output_dir, source, compaction_percent, None).await
}

/// How long after a build a plugin did not answer for the next one waits.
const RETRY_UNANSWERED_SECS: i64 = 600;

/// Note that pages were just made without the fields a plugin guards, for a
/// whole build in `retry_secs` or later ([`owed_build`]).
async fn mark_incomplete(pool: &PgPool, retry_secs: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO search_index_incomplete (id, rebuild_after) \
         VALUES (true, clock_timestamp() + make_interval(secs => $1)) \
         ON CONFLICT (id) DO UPDATE \
         SET marked_at = clock_timestamp(), rebuild_after = EXCLUDED.rebuild_after",
    )
    .bind(retry_secs as f64)
    .execute(pool)
    .await
    .context("failed to note that the search index lacks fields")?;
    Ok(())
}

/// The whole build the index is owed for a plugin that guards fields (B663).
struct OwedBuild {
    reason: &'static str,
    /// The mark it settles, once the plugins answer again.
    settles: Option<chrono::DateTime<chrono::Utc>>,
}

/// The build owed now, if one is.
///
/// While the plugin is missing (`missing`), one build takes out every field the
/// index still holds from before. Once it answers again, one puts them back.
async fn owed_build(pool: &PgPool, missing: bool) -> Result<Option<OwedBuild>> {
    let mark: Option<(chrono::DateTime<chrono::Utc>, bool, bool)> = sqlx::query_as(
        "SELECT marked_at, rebuild_after <= clock_timestamp(), emptied \
         FROM search_index_incomplete",
    )
    .fetch_optional(pool)
    .await
    .context("failed to read whether the search index lacks fields")?;
    let emptied = mark.is_some_and(|(_, _, emptied)| emptied);
    Ok(match (missing, mark) {
        (true, _) if !emptied => Some(OwedBuild {
            reason: "a plugin that guards fields is missing: no field may be in the index",
            settles: None,
        }),
        (false, Some((marked, true, _))) => Some(OwedBuild {
            reason: "the plugins that guard fields answer again: their fields come back",
            settles: Some(marked),
        }),
        _ => None,
    })
}

/// [`maybe_rebuild_index_with`]. `guard_missing` is whether a plugin that guards
/// fields is missing, `None` for a source that asks no plugin.
async fn maybe_rebuild<S: super::search_update::DocumentSource>(
    pool: &PgPool,
    output_dir: &Path,
    source: &S,
    compaction_percent: f64,
    guard_missing: Option<bool>,
) -> Result<bool> {
    // The plugin's table says whether the index is wanted at all, and carries
    // an operator's full rebuild request.
    let requested: Option<bool> =
        sqlx::query_scalar("SELECT rebuild_requested FROM pagefind_index_status WHERE id = 1")
            .fetch_optional(pool)
            .await
            .unwrap_or(None);
    let Some(requested) = requested else {
        return Ok(false);
    };
    if requested {
        sqlx::query("UPDATE pagefind_index_status SET rebuild_requested = false WHERE id = 1")
            .execute(pool)
            .await
            .context("failed to clear pagefind rebuild signal")?;
    }
    let owed = match guard_missing {
        Some(missing) => owed_build(pool, missing).await?,
        None => None,
    };
    let query_timestamp = chrono::Utc::now().timestamp();
    let options = super::search_update::RunOptions {
        full_build: match (requested, &owed) {
            (true, _) => Some("a full rebuild was requested".to_string()),
            (false, Some(owed)) => Some(owed.reason.to_string()),
            (false, None) => None,
        },
        compaction_percent,
        ..super::search_update::RunOptions::default()
    };
    let result = super::search_update::run_index(pool, output_dir, source, &options).await;
    // A requested build is the run's first full build; without one, the
    // request stands for the next run.
    let built = result
        .as_ref()
        .is_ok_and(|report| !report.full_builds.is_empty());
    if requested && !built {
        sqlx::query("UPDATE pagefind_index_status SET rebuild_requested = true WHERE id = 1")
            .execute(pool)
            .await
            .context("failed to keep the pagefind rebuild request")?;
        info!("the requested search index rebuild did not run; it is requested again");
    }
    if built {
        // A page made without its fields during this build has marked it again.
        let settled = match owed {
            Some(OwedBuild {
                settles: Some(marked),
                ..
            }) => sqlx::query("DELETE FROM search_index_incomplete WHERE marked_at = $1")
                .bind(marked)
                .execute(pool)
                .await
                .map(drop),
            // Published, so nothing from before is left.
            _ if guard_missing == Some(true) => {
                sqlx::query("UPDATE search_index_incomplete SET emptied = true WHERE NOT emptied")
                    .execute(pool)
                    .await
                    .map(drop)
            }
            _ => Ok(()),
        };
        settled.context("failed to note what the search index holds")?;
    }
    match result {
        Ok(report) => {
            if report.did_work() {
                sqlx::query(
                    "UPDATE pagefind_index_status SET last_indexed_at = $1, last_error = NULL \
                     WHERE id = 1",
                )
                .bind(query_timestamp)
                .execute(pool)
                .await
                .context("failed to update pagefind last_indexed_at")?;
            }
            Ok(report.did_work())
        }
        Err(e) => {
            // A publish that was not recorded is mended by the next run's entry
            // check; anything else is recorded and retried next run, the queue
            // intact.
            let error_msg = format!("{e:#}");
            sqlx::query("UPDATE pagefind_index_status SET last_error = $1 WHERE id = 1")
                .bind(&error_msg)
                .execute(pool)
                .await
                .ok();
            warn!(error = %e, "search index update failed");
            Err(e)
        }
    }
}

/// The candidate query of [`indexable_documents_for`]: published items on
/// Live (`$1`), restricted to `$2` when it is not NULL, and to `group`, the
/// anonymous visitor's group predicate, when there is one. Without one it is
/// the statement this export ran before groups. Content alone
/// ([`crate::content::kind::listable_predicate`]): a media item the visitor
/// may view through the content using it is not a page to find.
fn candidate_sql(group: Option<&str>) -> String {
    let group = group.map(|g| format!(" AND {g}")).unwrap_or_default();
    let kind = crate::content::kind::listable_predicate();
    format!(
        r#"
        SELECT tenant_id, id, current_revision_id, type, title, author_id, status, created, changed,
               promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind
        FROM item
        WHERE status = 1 AND {kind} AND stage_id = $1 AND ($2::uuid[] IS NULL OR id = ANY($2)){group}
        "#
    )
}

/// The items this index may carry, and the text each contributes.
///
/// The index is a **static file any visitor downloads**, so it is built as the
/// anonymous visitor: [`UserContext::anonymous`] carrying the permissions the
/// anonymous role actually holds, routed through
/// [`ItemService::filter_page_for_view`]. Both tiers matter here. The item tier
/// is why a site whose anonymous role does not hold `access content` no longer
/// publishes its content in a world-readable index; the field tier is why a
/// field `tap_field_access` denies an anonymous visitor is not indexed,
/// searchable, or quoted back in an excerpt.
///
/// Every value below — the body text and all four meta values — is built from
/// the **filtered** fields, so there is no second path to the field the first
/// one dropped. `title` is a column rather than a field and is not governed.
///
/// Comments follow the same rule from the other side: only the comments on an
/// item that survived the seam, and of those only the ones the item page shows
/// a visitor ([`crate::models::Comment::visible_on`]).
///
/// Six queries whatever the number of items (the group predicate for the
/// anonymous visitor reads none): the candidates, the anonymous
/// role's permissions, the search field configuration, the declared fields of
/// every type, the visible comments of every visible item, and the URL aliases.
/// Live published items are decided by the access fast path, which reads
/// nothing.
#[doc(hidden)]
pub async fn indexable_documents(pool: &PgPool, items: &ItemService) -> Result<Vec<IndexDocument>> {
    indexable_documents_for(pool, items, None).await
}

/// [`indexable_documents`] restricted to `ids` (every searchable item for
/// `None`): the same seam, the same rules, for the items one incremental
/// update applies. An id that is not searchable is simply absent.
#[doc(hidden)]
pub fn indexable_documents_for<'a>(
    pool: &'a PgPool,
    items: &'a ItemService,
    ids: Option<&'a [Uuid]>,
) -> crate::shallow::Shallow<'a, Result<Vec<IndexDocument>>> {
    crate::shallow::shallow(indexable_documents_for_boxed(pool, items, ids))
}

/// [`indexable_documents_for`]'s body, boxed by it (`crate::shallow`).
async fn indexable_documents_for_boxed(
    pool: &PgPool,
    items: &ItemService,
    ids: Option<&[Uuid]>,
) -> Result<Vec<IndexDocument>> {
    // The anonymous visitor, with the anonymous role's real permission set — not
    // a bare `UserContext::anonymous()`, whose empty set would deny everything
    // and quietly publish an empty index.
    let anon_permissions = Role::get_permissions(pool, ANONYMOUS_ROLE_ID)
        .await
        .context("failed to read the anonymous role's permissions")?;
    let mut anonymous = UserContext::anonymous();
    anonymous.permissions = anon_permissions;

    // The coarse candidate set: published, live stage, and what group rules
    // let the anonymous visitor see (B298b), so a private group's item never
    // reaches the static index's query. Exactly what the seam is then asked
    // about, rather than what it is trusted to have already been.
    let group = items
        .listing_group_predicate(&anonymous, None)
        .await
        .map(|p| p.to_sql());
    let candidates = sqlx::query_as::<_, Candidate>(AssertSqlSafe(candidate_sql(group.as_deref())))
        .bind(LIVE_STAGE_ID)
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to query items for pagefind index")?;

    let site_of: HashMap<Uuid, Uuid> = candidates
        .iter()
        .map(|c| (c.item.id, c.tenant_id))
        .collect();
    let mut sites: Vec<Uuid> = site_of.values().copied().collect();
    sites.sort_unstable();
    sites.dedup();
    // The search weights of each type, as the candidates' sites read them, once per
    // build, so the export indexes the fields the trigger indexes at the weights
    // it gives them.
    let field_configs = sqlx::query_as::<_, FieldConfigRow>(
        "SELECT s.id AS tenant_id, t.type AS item_type, w.field_name, w.weight \
         FROM unnest($1::uuid[]) AS s(id) \
         CROSS JOIN LATERAL item_types_of(s.id) t \
         CROSS JOIN LATERAL search_weights_of(s.id, t.type) w",
    )
    .bind(&sites)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut config_map: HashMap<(Uuid, String), Vec<(String, f32)>> = HashMap::new();
    for row in field_configs {
        let letter = row.weight.chars().next().unwrap_or('D');
        config_map
            .entry((row.tenant_id, row.item_type))
            .or_default()
            .push((row.field_name, pagefind_weight(letter)));
    }
    // The types of each candidate's site, as that site reads them, once per
    // build: the fields so every text field is indexed and not only the
    // configured ones, the switches so a type switched out of search, or its
    // comments, is left out (`SearchSwitches`, both on unless set to false).
    let mut types: HashMap<(Uuid, String), IndexedType> = HashMap::new();
    for row in sqlx::query_as::<_, TypeFieldsRow>(
        "SELECT s.id AS tenant_id, t.type, t.label, t.settings -> 'fields' AS fields, t.settings \
         FROM unnest($1::uuid[]) AS s(id) CROSS JOIN LATERAL item_types_of(s.id) t",
    )
    .bind(&sites)
    .fetch_all(pool)
    .await
    .context("failed to read content types for pagefind index")?
    {
        let configured = config_map.get(&(row.tenant_id, row.item_type.clone()));
        types.insert(
            (row.tenant_id, row.item_type.clone()),
            IndexedType::of(row, configured),
        );
    }
    // Every item has a type on its site; one whose type went meanwhile is left
    // out, and taken out by the change that made it go.
    let type_of = |item: &Item| {
        site_of
            .get(&item.id)
            .and_then(|site| types.get(&(*site, item.item_type.clone())))
    };
    let candidates: Vec<Item> = candidates
        .into_iter()
        .map(|c| c.item)
        .filter(|item| type_of(item).is_some_and(|t| t.switches.include && t.has_page))
        .collect();

    let page_size = candidates.len();
    let visible = items
        .filter_page_for_view(candidates, &anonymous, "view", page_size)
        .await;

    // Every visible comment on every visible item whose type has comments in
    // search, in one query.
    let visible_ids: Vec<Uuid> = visible
        .iter()
        .filter(|item| type_of(item).is_some_and(|t| t.switches.comments))
        .map(|item| item.id)
        .collect();
    let comment_rows = crate::models::Comment::visible_on(pool, &visible_ids).await?;
    let mut comments_by_item: HashMap<Uuid, Vec<String>> = HashMap::new();
    for row in comment_rows {
        // The subject folded in alongside the body, at the body's own weight:
        // a subject is not ranked differently from the text it labels, and a
        // comment with none contributes exactly what it always did.
        let mut text = row
            .subject
            .as_deref()
            .map(plain_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let body_text = plain_text(&row.body);
        if !body_text.is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&body_text);
        }
        if !text.is_empty() {
            comments_by_item.entry(row.item_id).or_default().push(text);
        }
    }

    // The site's default language, for an item that has none of its own: the
    // page then stems as the site's language, and no `unknown` index appears
    // beside the real ones (Pagefind would merge it into the most common
    // language anyway). English when no language is marked default, which is
    // also what `base.html` renders for `<html lang>` then.
    let default_language: String =
        sqlx::query_scalar("SELECT id FROM language WHERE is_default = true LIMIT 1")
            .fetch_optional(pool)
            .await
            .context("failed to read the default language for pagefind index")?
            .map(|id: String| pagefind_language(&id))
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "en".to_string());

    // Batch-load URL aliases so result cards link to friendly paths: each
    // item's canonical Live alias, the most recent, as the item page picks it.
    // One row per source, so a full build and an update restricted to a few
    // items always choose the same alias.
    let sources: Option<Vec<String>> =
        ids.map(|ids| ids.iter().map(|id| format!("/item/{id}")).collect());
    let alias_rows = sqlx::query_as::<_, AliasRow>(
        "SELECT DISTINCT ON (source) source, alias FROM url_alias \
         WHERE source LIKE '/item/%' AND stage_id = $1 \
           AND ($2::text[] IS NULL OR source = ANY($2)) \
         ORDER BY source, created DESC, id DESC",
    )
    .bind(LIVE_STAGE_ID)
    .bind(sources)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let alias_map: HashMap<String, String> = alias_rows
        .into_iter()
        .map(|r| (r.source, r.alias))
        .collect();

    let mut documents = Vec::with_capacity(visible.len());
    for item in &visible {
        let Some(of_type) = type_of(item) else {
            continue;
        };
        let fields = searchable_fields(
            &item.fields,
            &of_type.text_fields,
            &of_type.weights,
            &of_type.never,
        );

        // Use friendly URL alias if available, otherwise /item/{id}
        let source_path = format!("/item/{}", item.id);
        let url = alias_map.get(&source_path).cloned().unwrap_or(source_path);

        // Extract structured metadata from fields for richer result cards.
        // Each meta is read from a fixed field name, and none of them from a
        // Telephone field by that name on this type: the metas are shown on
        // the result card, so a phone number has no more business there than
        // it does in the indexed content.
        let item_telephones = &of_type.never;
        // The long text field under either of its two names (BL-21), so a
        // `page` item's result card is not left with no description.
        let description = meta_field_text(&item.fields, "field_description", item_telephones)
            .or_else(|| {
                let name = crate::content::body_field::body_field_name(&item.fields)?;
                if item_telephones.contains(name) {
                    None
                } else {
                    crate::content::body_field::body_text(&item.fields)
                }
            })
            .unwrap_or_default();
        // Plain text, then truncated, for a clean description meta.
        let description_clean = plain_text(&description);

        documents.push(IndexDocument {
            id: item.id,
            item_type: item.item_type.clone(),
            title: plain_text(&item.title),
            language: Some(pagefind_language(&item.language))
                .filter(|lang| !lang.is_empty() && lang != "und")
                .unwrap_or_else(|| default_language.clone()),
            url,
            fields,
            comments: comments_by_item.remove(&item.id).unwrap_or_default(),
            description: truncate_meta(&description_clean, 200),
            location: build_location_meta(&item.fields, item_telephones),
            event_dates: build_date_range_meta(&item.fields, item_telephones),
            created_display: format_unix_date(item.created),
            lens_meta: search_result_meta(
                &of_type.result_lens,
                item,
                &of_type.definitions,
                &of_type.label,
                &default_language,
                item_telephones,
            ),
        });
    }

    Ok(documents)
}

/// The Pagefind language key for a language code: trimmed and lowercased, as
/// Pagefind lowercases `<html lang>`.
fn pagefind_language(code: &str) -> String {
    code.trim().to_lowercase()
}

/// One item's HTML fragment, as the search index tokenizer reads it.
///
/// Pagefind indexes only inside `data-pagefind-body` when a page has one, so
/// everything searchable goes in there: the title, at weight A and still the
/// result's `title` meta, then each field in its own element at its own weight,
/// heaviest first, then each visible comment. The result URL stays the item's: a
/// match in a comment is a result for the item. The meta values sit outside the region; they are shown on
/// the result card but not searched.
///
/// `<html lang>` carries the document's language, so Pagefind stems the page
/// and files it under that language's index. A document with no language gets
/// no `lang`, as every page did before the native build.
///
/// Exposed (`#[doc(hidden)]`, re-exported from `cron`) beside
/// [`indexable_documents`] so a test can read the fragment without the CLI.
#[doc(hidden)]
pub fn render_fragment(document: &IndexDocument) -> String {
    let mut meta_tags = format!(
        "<meta data-pagefind-meta=\"type:{}\" />\n\
         <meta data-pagefind-meta=\"date:{}\" />",
        html_escape(&document.item_type),
        html_escape(&document.created_display),
    );

    if !document.description.is_empty() {
        meta_tags.push_str(&format!(
            "\n<meta data-pagefind-meta=\"description:{}\" />",
            html_escape(&document.description)
        ));
    }
    if !document.location.is_empty() {
        meta_tags.push_str(&format!(
            "\n<meta data-pagefind-meta=\"location:{}\" />",
            html_escape(&document.location)
        ));
    }
    if !document.event_dates.is_empty() {
        meta_tags.push_str(&format!(
            "\n<meta data-pagefind-meta=\"event_dates:{}\" />",
            html_escape(&document.event_dates)
        ));
    }

    // The `search_result` lens's own metadata, in its order: `lens` names
    // the keys, `lens_<key>` holds each one's text.
    if !document.lens_meta.is_empty() {
        let keys: Vec<&str> = document.lens_meta.iter().map(|(k, _)| k.as_str()).collect();
        meta_tags.push_str(&format!(
            "\n<meta data-pagefind-meta=\"lens:{}\" />",
            html_escape(&keys.join(","))
        ));
        for (key, text) in &document.lens_meta {
            meta_tags.push_str(&format!(
                "\n<meta data-pagefind-meta=\"lens_{}:{}\" />",
                html_escape(key),
                html_escape(text)
            ));
        }
    }

    // Store the item URL as a meta tag. Pagefind treats `url` as
    // a special key that overrides the auto-detected file URL.
    meta_tags.push_str(&format!(
        "\n<meta data-pagefind-meta=\"url:{}\" />",
        html_escape(&document.url)
    ));

    let mut body = format!(
        "<h1 data-pagefind-meta=\"title\" data-pagefind-weight=\"{:.1}\">{}</h1>",
        pagefind_weight('A'),
        html_escape(&document.title),
    );
    for field in &document.fields {
        body.push_str(&format!(
            "\n<p data-pagefind-weight=\"{:.1}\">{}</p>",
            field.weight,
            html_escape(&field.text),
        ));
    }
    // Comments last, each in its own element at Pagefind's default weight.
    for comment in &document.comments {
        body.push_str(&format!("\n<p>{}</p>", html_escape(comment)));
    }

    let lang = if document.language.is_empty() {
        String::new()
    } else {
        format!(" lang=\"{}\"", html_escape(&document.language))
    };
    format!(
        "<html{lang}><head><title>{title}</title></head>\n\
         <body>\n\
         <div data-pagefind-body>\n{body}\n</div>\n\
         {meta_tags}\n\
         </body></html>",
        title = html_escape(&document.title),
    )
}

/// One meta's text, read from the field `name`, unless `name` is a
/// Telephone field on the item's type (`telephones`).
fn meta_field_text(
    fields: &serde_json::Value,
    name: &str,
    telephones: &std::collections::HashSet<String>,
) -> Option<String> {
    if telephones.contains(name) {
        return None;
    }
    extract_field_text(fields, name)
}

/// Build a location string from city/country fields.
fn build_location_meta(
    fields: &serde_json::Value,
    telephones: &std::collections::HashSet<String>,
) -> String {
    let city = meta_field_text(fields, "field_city", telephones).unwrap_or_default();
    let country = meta_field_text(fields, "field_country", telephones).unwrap_or_default();
    match (city.is_empty(), country.is_empty()) {
        (true, true) => String::new(),
        (false, true) => city,
        (true, false) => country,
        (false, false) => format!("{city}, {country}"),
    }
}

/// Build a date range string from date start/end fields.
fn build_date_range_meta(
    fields: &serde_json::Value,
    telephones: &std::collections::HashSet<String>,
) -> String {
    let start = meta_field_text(fields, "field_date_start", telephones).unwrap_or_default();
    let end = meta_field_text(fields, "field_date_end", telephones).unwrap_or_default();
    match (start.is_empty(), end.is_empty()) {
        (true, true) => String::new(),
        (false, true) => start,
        (true, false) => end,
        (false, false) => format!("{start} – {end}"),
    }
}

/// What the `search_result` lens `lens` shows of `item` besides its title
/// and excerpt, as text, in the lens's order: each field planned by the
/// display planner exactly as a page plans it, then written as its text
/// (the type's `label`, a date in its look's form, a range with its end).
/// Nothing is loaded for the plan, so a look that draws another item, a
/// file or a term writes nothing: the index never names what a visitor
/// could not be shown. `item`'s fields already went through the anonymous
/// visitor's field access filter. A Telephone field (`telephones`) is never
/// written, as it is never indexed.
fn search_result_meta(
    lens: &crate::display::lens::ResolvedLens,
    item: &Item,
    definitions: &[trovato_sdk::types::FieldDefinition],
    label: &str,
    language: &str,
    telephones: &std::collections::HashSet<String>,
) -> Vec<(String, String)> {
    use crate::display::plan;
    let data = plan::ItemData {
        id: Some(item.id),
        item_type: item.item_type.clone(),
        title: item.title.clone(),
        fields: item.fields.clone(),
        definitions: definitions.to_vec(),
        meta: plan::ItemMeta {
            created: Some(item.created),
            changed: Some(item.changed),
            type_label: Some(label.to_string()),
            ..plan::ItemMeta::default()
        },
    };
    let visibility = plan::FieldVisibility::allow(
        item.fields
            .as_object()
            .into_iter()
            .flat_map(|o| o.keys())
            .filter(|name| !telephones.contains(*name))
            .cloned(),
    );
    let support = plan::Support::default();
    let context = plan::Context {
        now: chrono::Utc::now().timestamp(),
        image_sizes: None,
        card_link: false,
        eager_first_image: false,
        ..plan::Context::default()
    };
    let tree = plan::plan_display(&plan::DisplayInput {
        item: &data,
        lens,
        visibility: &visibility,
        locale: language,
        support: &support,
        context: &context,
        path: plan::TraversalPath::starting_at(data.id),
    });
    tree.lens
        .fields()
        .filter(|f| !matches!(f.field.as_str(), "title" | "excerpt" | "read_more"))
        .filter_map(|f| {
            let text = truncate_meta(f.plain_text().trim(), 200);
            (!text.is_empty()).then(|| (f.field.clone(), text))
        })
        .collect()
}

/// Format a Unix timestamp as a human-readable date (YYYY-MM-DD).
fn format_unix_date(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| timestamp.to_string())
}

/// Truncate a string to at most `max_len` bytes on a char boundary.
fn truncate_meta(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    let mut end = max_len;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// What text a field type contributes to search: a `Text`/`TextLong` value
/// (and its summary), a Link's `title` (never its `uri`, and nothing of a link
/// to an item), or a List's label
/// for the key it stores (looked up in its own `allowed_values`). A
/// Telephone's number is never indexed.
#[derive(Debug, Clone)]
enum SearchFieldKind {
    Text,
    Link,
    List(Vec<(String, String)>),
}

impl SearchFieldKind {
    fn of(field_type: &trovato_sdk::types::FieldType, settings: &serde_json::Value) -> Self {
        use trovato_sdk::types::FieldType;
        match field_type {
            FieldType::Link => Self::Link,
            FieldType::List => Self::List(crate::content::field_value::list_options(settings)),
            _ => Self::Text,
        }
    }
}

/// One field name this type declares text for, and what kind of text it is.
#[derive(Debug, Clone)]
struct SearchableField {
    name: String,
    kind: SearchFieldKind,
}

/// Every text field an item has text in, as plain text, heaviest first, then by
/// field name.
///
/// Which fields: every text field the type declares (`text_fields`), every
/// field configured in `search_field_config` (`configs`), and the long text
/// field under either of its names (BL-21), so a type that declares no fields
/// is still findable by its body. Each at its configured weight, D when it has
/// none: the configuration says how much a field counts, never whether it is
/// searched at all. `fields` is the item's fields after the anonymous field
/// access pass, so a field the seam dropped is not there to be read.
fn searchable_fields(
    fields: &serde_json::Value,
    text_fields: &[SearchableField],
    configs: &[(String, f32)],
    telephone_fields: &std::collections::HashSet<String>,
) -> Vec<IndexedField> {
    let mut names: Vec<(&str, &SearchFieldKind)> = text_fields
        .iter()
        .map(|f| (f.name.as_str(), &f.kind))
        .collect();
    for (name, _) in configs {
        if !names.iter().any(|(n, _)| *n == name) {
            names.push((name.as_str(), &SearchFieldKind::Text));
        }
    }
    // The long text field's fallback names (BL-21) assume a field by either
    // name is text, which held until a type could name a field `field_body`
    // or `body` and give it a different kind: a Telephone field with one of
    // those names must still never be indexed, so it is excluded here too,
    // the same as a `search_field_config` entry.
    for name in crate::content::body_field::BODY_FIELD_NAMES {
        if !names.iter().any(|(n, _)| *n == name) && !telephone_fields.contains(name) {
            names.push((name, &SearchFieldKind::Text));
        }
    }
    names.sort_unstable_by_key(|(n, _)| *n);
    names.dedup_by_key(|(n, _)| *n);

    let mut indexed: Vec<IndexedField> = names
        .into_iter()
        .filter_map(|(name, kind)| {
            let text = field_plain_text(fields, name, kind)?;
            let weight = configs
                .iter()
                .find(|(configured, _)| configured == name)
                .map(|(_, weight)| *weight)
                .unwrap_or_else(|| pagefind_weight('D'));
            Some(IndexedField {
                name: name.to_string(),
                weight,
                text,
            })
        })
        .collect();

    indexed.sort_by(|a, b| {
        b.weight
            .total_cmp(&a.weight)
            .then_with(|| a.name.cmp(&b.name))
    });
    indexed
}

/// One field's searchable text, as plain text, read the way its
/// [`SearchFieldKind`] says to: a `Text`/`TextLong` value (and its summary), a
/// Link's `title`, or a List's label for the key it stores. A field holding
/// more than one value (an array) contributes every value. `None` when
/// nothing is left.
fn field_plain_text(
    fields: &serde_json::Value,
    name: &str,
    kind: &SearchFieldKind,
) -> Option<String> {
    fn collect_text<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
        match value {
            serde_json::Value::String(s) => out.push(s),
            serde_json::Value::Object(obj) => {
                for key in ["value", "summary"] {
                    if let Some(serde_json::Value::String(s)) = obj.get(key) {
                        out.push(s);
                    }
                }
            }
            serde_json::Value::Array(values) => {
                for v in values {
                    collect_text(v, out);
                }
            }
            _ => {}
        }
    }
    fn collect_link<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
        match value {
            // The text of a link to an item is for who may see the item, which
            // one index for every visitor cannot ask, now or once it is hidden.
            serde_json::Value::Object(obj) if !obj.contains_key("target_item") => {
                if let Some(serde_json::Value::String(s)) = obj.get("title") {
                    out.push(s);
                }
            }
            serde_json::Value::Array(values) => {
                for v in values {
                    collect_link(v, out);
                }
            }
            _ => {}
        }
    }
    fn collect_list(
        value: &serde_json::Value,
        options: &[(String, String)],
        out: &mut Vec<String>,
    ) {
        match value {
            serde_json::Value::String(key) => {
                if let Some((_, label)) = options.iter().find(|(k, _)| k == key) {
                    out.push(label.clone());
                }
            }
            serde_json::Value::Array(values) => {
                for v in values {
                    collect_list(v, options, out);
                }
            }
            _ => {}
        }
    }

    let value = fields.get(name)?;
    let joined = match kind {
        SearchFieldKind::Text => {
            let mut parts = Vec::new();
            collect_text(value, &mut parts);
            parts.join(" ")
        }
        SearchFieldKind::Link => {
            let mut parts = Vec::new();
            collect_link(value, &mut parts);
            parts.join(" ")
        }
        SearchFieldKind::List(options) => {
            let mut parts = Vec::new();
            collect_list(value, options, &mut parts);
            parts.join(" ")
        }
    };
    let text = plain_text(&joined);
    (!text.is_empty()).then_some(text)
}

/// Extract text from a single JSONB field.
///
/// Handles both `{field_name: {value: "..."}}` (structured) and
/// `{field_name: "..."}` (plain string) formats.
fn extract_field_text(fields: &serde_json::Value, field_name: &str) -> Option<String> {
    crate::content::body_field::field_text(fields, field_name)
}

/// A field kind whose value is never search text: a phone number, or a wall clock
/// time with its zone.
fn never_indexed(field_type: &trovato_sdk::types::FieldType) -> bool {
    matches!(
        field_type,
        trovato_sdk::types::FieldType::Telephone | trovato_sdk::types::FieldType::DateTime
    )
}

#[cfg(test)]
mod group_tests {
    use super::*;

    /// A DateTime is kept out of the index as a Telephone is, so neither its
    /// name nor a `body` fallback can make its wall clock value searchable.
    #[test]
    fn a_date_time_is_never_indexed() {
        use trovato_sdk::types::FieldType;
        assert!(never_indexed(&FieldType::DateTime));
        assert!(never_indexed(&FieldType::Telephone));
        assert!(!never_indexed(&FieldType::TextLong));
    }

    /// Without group rules the export's candidate query is the one it ran
    /// before groups (B298b).
    #[test]
    fn without_group_rules_the_candidate_query_is_unchanged() {
        assert_eq!(
            candidate_sql(None),
            r#"
        SELECT tenant_id, id, current_revision_id, type, title, author_id, status, created, changed,
               promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind
        FROM item
        WHERE status = 1 AND kind = 0 AND stage_id = $1 AND ($2::uuid[] IS NULL OR id = ANY($2))
        "#
        );
        assert!(candidate_sql(Some("(G)")).contains("id = ANY($2)) AND (G)\n"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod lens_meta_tests {
    use super::*;
    use trovato_sdk::types::{FieldDefinition, FieldType};

    fn item(fields: serde_json::Value) -> Item {
        serde_json::from_value(serde_json::json!({
            "id": Uuid::nil(), "current_revision_id": null, "type": "event",
            "title": "Regatta", "author_id": Uuid::nil(), "status": 1,
            "created": 1_894_708_800, "changed": 1_894_708_800,
            "promote": 0, "sticky": 0, "fields": fields, "stage_id": Uuid::nil(),
            "language": "en", "item_group_id": Uuid::nil(),
        }))
        .unwrap()
    }

    /// The index's metadata is what the planner prepares: a date range
    /// writes its end with the look's separator, as the page draws it, and
    /// a reference look writes nothing, so a target's id never reaches the
    /// public index whether or not a visitor may view it.
    #[test]
    fn the_metadata_is_the_planner_s_text_and_names_no_other_item() {
        let fields = vec![
            FieldDefinition::new("field_start", FieldType::Date),
            FieldDefinition::new("field_end", FieldType::Date),
            FieldDefinition::new("field_host", FieldType::RecordReference("club".into())),
        ];
        let target = "0193a5a0-0001-7000-8000-0000000000aa";
        let regatta = item(serde_json::json!({
            "field_start": "2030-06-01",
            "field_end": "2030-06-03",
            "field_host": target,
        }));
        let configured: crate::display::lens::LensConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "field_start", "look": "date_range", "settings": { "end_field": "field_end", "separator": " to " } },
                { "field": "field_host", "look": "reference_id" },
                { "field": "field_host", "look": "reference_label" }
            ]
        }))
        .unwrap();
        let configured = crate::display::lens::ResolvedLens {
            lens: crate::display::lens::SEARCH_RESULT.into(),
            config: configured,
            generated: false,
            version: 1,
        };
        let meta = search_result_meta(
            &configured,
            &regatta,
            &fields,
            "Event",
            "en",
            &Default::default(),
        );
        assert_eq!(
            meta,
            vec![(
                "field_start".to_string(),
                "Jun 1, 2030 to Jun 3, 2030".to_string()
            )]
        );
        assert!(!format!("{meta:?}").contains(target), "{meta:?}");
    }

    /// The generated `search_result` lens writes its type label and date,
    /// in its order, as text; a configured one writes the fields it names,
    /// in its looks' formats. Nothing is markup, and the fragment escapes
    /// each value once.
    #[test]
    fn the_search_result_lens_writes_its_metadata() {
        let fields = vec![
            FieldDefinition::new("field_when", FieldType::Date),
            FieldDefinition::new("field_venue", FieldType::Text { max_length: None }),
        ];
        let generated = crate::display::lens::ResolvedLens::generated(
            crate::display::lens::SEARCH_RESULT,
            &fields,
        );
        let regatta = item(serde_json::json!({
            "field_when": 1_896_000_000,
            "field_venue": { "value": "Pier & quay" },
        }));
        let meta = search_result_meta(
            &generated,
            &regatta,
            &fields,
            "Event",
            "en",
            &Default::default(),
        );
        assert_eq!(
            meta,
            vec![
                ("type".to_string(), "Event".to_string()),
                ("created".to_string(), "Jan 15, 2030".to_string()),
            ]
        );

        let configured: crate::display::lens::LensConfig =
            serde_json::from_value(serde_json::json!({
                "fields": [
                    { "field": "title", "look": "title" },
                    { "field": "field_venue", "look": "text_plain" },
                    { "field": "field_when", "look": "date_iso" },
                    { "field": "field_missing", "look": "text_plain" }
                ]
            }))
            .unwrap();
        let configured = crate::display::lens::ResolvedLens {
            lens: crate::display::lens::SEARCH_RESULT.into(),
            config: configured,
            generated: false,
            version: 1,
        };
        let meta = search_result_meta(
            &configured,
            &regatta,
            &fields,
            "Event",
            "en",
            &Default::default(),
        );
        assert_eq!(
            meta,
            vec![
                ("field_venue".to_string(), "Pier & quay".to_string()),
                ("field_when".to_string(), "2030-01-30T10:40:00Z".to_string()),
            ]
        );
        // A Telephone field is never indexed, even when the lens shows it.
        let phones: std::collections::HashSet<String> = ["field_venue".to_string()].into();
        let phone_meta = search_result_meta(&configured, &regatta, &fields, "Event", "en", &phones);
        assert!(
            phone_meta.iter().all(|(key, _)| key != "field_venue"),
            "{phone_meta:?}"
        );

        let document = IndexDocument {
            id: Uuid::nil(),
            item_type: "event".into(),
            title: "Regatta".into(),
            language: "en".into(),
            url: "/regatta".into(),
            fields: Vec::new(),
            comments: Vec::new(),
            description: String::new(),
            location: String::new(),
            event_dates: String::new(),
            created_display: "2030-01-15".into(),
            lens_meta: meta,
        };
        let fragment = render_fragment(&document);
        assert!(
            fragment.contains("data-pagefind-meta=\"lens:field_venue,field_when\""),
            "{fragment}"
        );
        assert!(
            fragment.contains("data-pagefind-meta=\"lens_field_venue:Pier &amp; quay\""),
            "{fragment}"
        );
    }
}
