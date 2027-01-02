//! Item model and CRUD operations.
//!
//! Items are the core content records in Trovato (like nodes in Drupal).
//! They support JSONB field storage and revision history.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::stage::LIVE_STAGE_ID;
use crate::content::media_uploads::NewMedia;

/// Item columns needed for a site listing, without the content document.
#[derive(sqlx::FromRow)]
pub(crate) struct ItemSummary {
    pub(crate) id: Uuid,
    #[sqlx(rename = "type")]
    pub(crate) item_type: String,
    pub(crate) status: i16,
    pub(crate) title: String,
    pub(crate) changed: i64,
}

/// Item record (content record).
///
/// SYNC: field names and types must match `crates/plugin-sdk/src/types.rs` Item.
/// The kernel serializes this struct via `serde_json::to_string()` for tap dispatch.
/// The SDK deserializes it. Extra kernel-only fields (promote, sticky, language,
/// item_group_id) are safely ignored by the SDK's serde.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Item {
    /// Unique identifier (UUIDv7).
    pub id: Uuid,

    /// Current revision ID (null for unsaved items).
    pub current_revision_id: Option<Uuid>,

    /// Content type machine name.
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    pub item_type: String,

    /// Item title.
    pub title: String,

    /// Author user ID.
    pub author_id: Uuid,

    /// Publication status (0 = unpublished, 1 = published).
    pub status: i16,

    /// Unix timestamp when created.
    pub created: i64,

    /// Unix timestamp when last changed.
    pub changed: i64,

    /// Promote to front page flag.
    pub promote: i16,

    /// Sticky at top of lists flag.
    pub sticky: i16,

    /// Dynamic field storage (JSONB).
    pub fields: serde_json::Value,

    /// Stage UUID referencing category_tag(id) in the "stages" category.
    pub stage_id: Uuid,

    /// Language code (default: 'en').
    pub language: String,

    /// Group ID linking copies of the same logical item across stages.
    pub item_group_id: Uuid,

    /// Data retention period in days (NULL = keep indefinitely).
    #[serde(default)]
    pub retention_days: Option<i32>,

    /// This item's own override of its type's comment setting (B239):
    /// `None` is `inherit` (use the type's own `comment_mode`, what every
    /// item holds before this), `Some("open" | "closed" | "hidden")` wins
    /// over the type's setting for this item alone. Not revisioned, as
    /// `promote` and `sticky` are not. See
    /// `content::comment_settings::effective_mode`.
    #[serde(default)]
    pub comment_mode: Option<String>,

    /// Its kind's code (`item.kind`), which the database copies from its
    /// type's kind and never lets a writer change (BG11 part 5a); content is
    /// [`crate::content::kind::CONTENT_CODE`]. The access rule's Kind step
    /// reads it, so every statement that loads an item selects it. Not
    /// serialized: an item's JSON (tap payloads, the API) is unchanged, and
    /// nothing reads an item back from JSON.
    #[serde(skip)]
    pub kind: i16,
}

/// A promoted item and its stored comment count
/// ([`Item::list_promoted_counted`]).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Promoted {
    /// The item.
    #[sqlx(flatten)]
    pub item: Item,
    /// How many comments a visitor of the item sees
    /// ([`crate::aggregate::COMMENTS`]).
    pub comment_count: i64,
}

/// Item revision record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ItemRevision {
    /// Unique identifier (UUIDv7).
    pub id: Uuid,

    /// Parent item ID.
    pub item_id: Uuid,

    /// Author of this revision.
    pub author_id: Uuid,

    /// Title at this revision.
    pub title: String,

    /// Status at this revision.
    pub status: i16,

    /// Fields at this revision.
    pub fields: serde_json::Value,

    /// Unix timestamp when this revision was created.
    pub created: i64,

    /// Revision log message.
    pub log: Option<String>,

    /// Reserved for a structured change summary. **Nothing writes it yet**:
    /// neither `INSERT INTO item_revision` names the column, so it is NULL on
    /// every revision. A comparison of two revisions is computed from their
    /// `fields` snapshots (`content::revision_compare`), not read from here.
    #[serde(default)]
    pub change_summary: Option<serde_json::Value>,

    /// Reserved for "AI was involved in this revision". **Nothing writes it
    /// yet**: every revision carries the column default.
    #[serde(default)]
    pub ai_generated: Option<bool>,

    /// The content moderation state of this revision, `draft`, `published` or
    /// `archived`, on a moderated type (`content::moderation`). `None` on a
    /// revision saved while the type was not moderated, which reads as
    /// published or draft from its `status`.
    #[serde(default)]
    #[sqlx(default)]
    pub moderation_state: Option<String>,
}

/// One row of the moderated content list ([`Item::list_moderated`]): an item
/// and its latest revision.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ModeratedItem {
    /// The item.
    pub id: Uuid,
    /// Its content type.
    pub item_type: String,
    /// The latest revision's title.
    pub title: String,
    /// Who saved the latest revision.
    pub author_id: Uuid,
    /// When the latest revision was saved, a Unix timestamp.
    pub changed: i64,
    /// The latest revision's state: a state id of the workflow the item's
    /// type uses, never a published one (`Item::list_moderated` excludes
    /// those). Look it up in that type's workflow for a label; the id alone
    /// does not say which workflow produced it.
    pub state: String,
    /// The id of the workflow that read `state`; `None` when the caller named
    /// no workflows (the legacy [`Item::list_moderated`]).
    pub workflow: Option<String>,
    /// Whether the latest revision is a draft ahead of the published one.
    pub ahead: bool,
}

/// One row of the moderated content list that is an item's words in one
/// language ([`Item::list_moderated_translations`]).
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ModeratedTranslation {
    /// The item that is translated.
    pub item_id: Uuid,
    /// The language.
    pub language: String,
    /// The latest version of the translation.
    pub version: Uuid,
    /// The original's content type.
    pub item_type: String,
    /// The latest version's title.
    pub title: String,
    /// Who saved it.
    pub author_id: Uuid,
    /// When it was saved, a Unix timestamp.
    pub changed: i64,
    /// Its state, as [`ModeratedItem::state`].
    pub state: String,
    /// Whether it is a draft beside words that are published.
    pub ahead: bool,
}

/// Each of `types` with its workflow, as the moderated lists give them to the
/// database: a stored state its workflow no longer names (or none, from before
/// the type was moderated) is read as the write path reads it, from the
/// revision's status.
fn resolved_states(
    types: &[(String, crate::content::moderation::ModerationWorkflow)],
) -> serde_json::Value {
    types
        .iter()
        .map(|(item_type, w)| {
            serde_json::json!({
                "type": item_type,
                "wf": w.id,
                "known": w.states.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                "pub": w.state_of(None, 1),
                "def": w.state_of(None, 0),
            })
        })
        .collect()
}

/// Input for creating a new item.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateItem {
    pub item_type: String,
    pub title: String,
    pub author_id: Uuid,
    pub status: Option<i16>,
    pub promote: Option<i16>,
    pub sticky: Option<i16>,
    pub fields: Option<serde_json::Value>,
    pub stage_id: Option<Uuid>,
    pub language: Option<String>,
    pub log: Option<String>,
}

/// What a save holds before its item's row, because another writer takes the two
/// in that order: the other way round, each would wait for the other.
#[derive(Clone, Copy)]
pub(crate) enum HeldFirst<'a> {
    /// Nothing: the row is the first.
    Nothing,
    /// The menu of a menu link ([`crate::content::menu_tree`]).
    Menu,
    /// The account a profile is of: whoever deletes an account, or takes it over
    /// for a site, holds it and then its profile
    /// ([`crate::content::profile_kind`]). With what the save writes of the account
    /// itself, when it does.
    Account(
        Uuid,
        Option<&'a crate::content::profile_kind::AccountWrite<'a>>,
    ),
}

impl HeldFirst<'_> {
    /// Take the account of a profile, or write it, and then the profile's language when
    /// `addresses` says that its address changes; nothing for another item. `writer` is
    /// who saves. The caller holds the menus.
    async fn hold_account(
        self,
        tx: &mut sqlx::PgConnection,
        writer: Uuid,
        addresses: bool,
    ) -> Result<()> {
        use crate::content::profile_kind::{hold_accounts, hold_language};
        let Self::Account(account, written) = self else {
            return Ok(());
        };
        match written {
            Some(written) => written.write_in(tx).await?,
            None => hold_accounts(tx, &[account, writer]).await?,
        }
        if addresses {
            hold_language(tx, account).await?;
        }
        Ok(())
    }
}

/// The version of a moderated item a save was decided on: its row, and the
/// revision whose state the save leaves. Read without a lock, so the write
/// checks it again once it holds the row ([`Item::unmoved`]).
#[derive(Debug, Clone)]
pub(crate) struct DecidedOn {
    /// `item.status`.
    pub status: i16,
    /// `item.current_revision_id`.
    pub current: Option<Uuid>,
    /// The stage the save is made in, for an item it does not own.
    pub stage: Option<Uuid>,
    /// The latest revision of the item's Live history, or the stage's pending
    /// one.
    pub latest: Option<Uuid>,
    /// For a stage's first edit, the state the item's current revision
    /// records, which the edit leaves.
    pub base_state: Option<String>,
}

/// A save was decided on a version of the item another save has replaced.
/// Nothing was written; the save is decided again.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MovedSinceRead;

impl std::fmt::Display for MovedSinceRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the item was changed by another save; try again")
    }
}

impl std::error::Error for MovedSinceRead {}

/// A save named the revision it was decided on, and the item has another one
/// now. Nothing was written, and the save is not decided again: that is its
/// caller's to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevisionChanged;

impl std::fmt::Display for RevisionChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the item has changed since the revision this save was decided on")
    }
}

impl std::error::Error for RevisionChanged {}

/// Input for updating an item.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateItem {
    pub title: Option<String>,
    pub status: Option<i16>,
    pub promote: Option<i16>,
    pub sticky: Option<i16>,
    pub fields: Option<serde_json::Value>,
    pub log: Option<String>,
    /// Move the item to this stage. `None` leaves it where it is.
    ///
    /// The model moves it, with its URL aliases and menu links, in the same
    /// transaction as the revision, and decides nothing: whether this user may
    /// make the move is `ItemService::update`'s question.
    #[serde(default)]
    pub stage_id: Option<Uuid>,
    /// Give the item this author. `None` leaves it.
    ///
    /// Only a holder of `administer content` may change it; the model stores
    /// what it is given, and `ItemService::update` decides (B107).
    #[serde(default)]
    pub author_id: Option<Uuid>,
    /// Set the item's authored on time, a Unix timestamp. `None` leaves it.
    /// Decided as [`Self::author_id`] is.
    #[serde(default)]
    pub created: Option<i64>,
}

/// The `AND ...` conditions of the filtered item lists and counts, their
/// placeholders numbered in the order the values are bound, with the number
/// of the next placeholder. `group` (a group predicate with its values
/// written in) comes last and binds nothing; without it the conditions are
/// what they were before groups.
fn filter_conditions(
    item_type: bool,
    status: bool,
    author_id: bool,
    stage_ids: bool,
    group: Option<&str>,
) -> (String, usize) {
    let mut param_idx = 1;
    let mut conditions = String::new();
    if item_type {
        conditions.push_str(&format!(" AND type = ${param_idx}"));
        param_idx += 1;
    }
    if status {
        conditions.push_str(&format!(" AND status = ${param_idx}"));
        param_idx += 1;
    }
    if author_id {
        conditions.push_str(&format!(" AND author_id = ${param_idx}"));
        param_idx += 1;
    }
    if stage_ids {
        conditions.push_str(&format!(" AND stage_id = ANY(${param_idx})"));
        param_idx += 1;
    }
    // The site first: group rules only narrow what it admits (hosted
    // tenancy part 7).
    conditions.push_str(&format!(
        " AND {}",
        crate::content::kind::listable_predicate()
    ));
    conditions.push_str(&crate::tenant_scope::sql_filter("tenant_id"));
    if let Some(g) = group {
        conditions.push_str(&format!(" AND {g}"));
    }
    (conditions, param_idx)
}

/// Where an item of a kind that is somewhere is.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Place<'a> {
    /// A comment, on this item at this thread key
    /// ([`crate::content::comment_kind`]).
    Host(Uuid, &'a str),
    /// A menu link, in this menu of the site
    /// ([`crate::content::menu_link_kind`]), and what its save asks for besides.
    Menu(&'a str, &'a super::menu_link_store::LinkWrite),
    /// A tag, in this category of the site
    /// ([`crate::content::tag_kind`]).
    Category(&'a str),
}

/// The revisions of an item's Live history, as a predicate over
/// `item_revision`: made on Live, or a stage revision a publish made current
/// (B441). The rest are a stage's own. A correlated `EXISTS`, probing the
/// record's primary key per revision read: an `IN` list here plans as a hash
/// of every revision ever published, on each read.
const LIVE_HISTORY: &str = "(item_revision.stage_id IS NULL OR EXISTS (SELECT 1 FROM \
     stage_published_revision sp WHERE sp.revision_id = item_revision.id))";

/// The candidates for an item's latest Live revision, as rows `(rid, at,
/// ord)`: its newest revision made on Live, by when it was made, and its
/// newest published stage revision, by when it was published. `{item}` is
/// the item id's expression. Each is one bounded index read
/// (`item_revision_live_latest`, `stage_published_revision_item`), so the
/// cost does not grow with the item's history (B441).
const NEWEST_LIVE_HISTORY: &str = "(SELECT lr.id AS rid, lr.created AS at, lr.id AS ord \
     FROM item_revision lr WHERE lr.item_id = {item} AND lr.stage_id IS NULL \
     ORDER BY lr.created DESC, lr.id DESC LIMIT 1) \
     UNION ALL (SELECT sp.revision_id, sp.published_at, sp.publish_order \
     FROM stage_published_revision sp WHERE sp.item_id = {item} \
     ORDER BY sp.published_at DESC, sp.publish_order DESC LIMIT 1)";

/// SQL for the id of the latest version of the item `item` (a parameter or a
/// column, never a value) in its Live history, as [`Item::latest_revision`]
/// reads it: the draft that waits, when that is not the current one.
pub(crate) fn latest_version_sql(item: &str) -> String {
    format!(
        "(SELECT w.rid FROM ({newest}) w ORDER BY w.at DESC, w.ord DESC LIMIT 1)",
        newest = NEWEST_LIVE_HISTORY.replace("{item}", item)
    )
}

/// [`latest_version_sql`] over the rows of an item as a publish's record keeps
/// them, JSON: its `revisions`, and the `published` stage revisions among them. In
/// the same order, a stage's own revisions left out.
pub(crate) fn latest_kept_version(
    revisions: &[serde_json::Value],
    published: &[serde_json::Value],
) -> Option<Uuid> {
    use serde_json::Value;
    let id = |row: &Value, field: &str| {
        let id = row.get(field).and_then(Value::as_str)?;
        Uuid::parse_str(id).ok()
    };
    let at = |row: &Value, field: &str| row.get(field).and_then(Value::as_i64).unwrap_or(0);
    let made = revisions
        .iter()
        .filter(|r| r.get("stage_id").is_none_or(Value::is_null))
        .filter_map(|r| Some((at(r, "created"), id(r, "id")?, id(r, "id")?)))
        .max();
    let reached = published
        .iter()
        .filter_map(|p| {
            Some((
                at(p, "published_at"),
                id(p, "publish_order")?,
                id(p, "revision_id")?,
            ))
        })
        .max();
    made.max(reached).map(|(_, _, version)| version)
}

impl Item {
    /// Check if this item is published.
    pub fn is_published(&self) -> bool {
        self.status == 1
    }

    /// Check if this item is promoted to front page.
    pub fn is_promoted(&self) -> bool {
        self.promote == 1
    }

    /// Check if this item is sticky.
    pub fn is_sticky(&self) -> bool {
        self.sticky == 1
    }

    /// Find an item by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        // Another site's item does not exist in this request's site.
        Ok(Self::find_by_id_with_tenant(pool, id)
            .await?
            .and_then(|(item, tenant)| crate::tenant_scope::admits(tenant).then_some(item)))
    }

    /// The item `id` with the site it belongs to, whatever site the current
    /// request is on: for a cache shared by every site, which checks the
    /// site itself on every read (hosted tenancy part 2).
    pub async fn find_by_id_with_tenant(pool: &PgPool, id: Uuid) -> Result<Option<(Self, Uuid)>> {
        use sqlx::{FromRow, Row};
        let row = sqlx::query(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind, tenant_id FROM item WHERE id = $1"
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch item by id")?;
        row.map(|row| -> Result<(Self, Uuid)> {
            let tenant: Uuid = row.try_get("tenant_id").context("item tenant")?;
            Ok((Self::from_row(&row).context("item row")?, tenant))
        })
        .transpose()
    }

    /// Every item whose id is in `ids`, each with the site it belongs to,
    /// whatever site the current request is on, in one query: the batch form
    /// of [`Self::find_by_id_with_tenant`], for the item cache. Missing ids
    /// are simply absent from the result.
    pub async fn find_by_ids_with_tenant(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<(Self, Uuid)>> {
        use sqlx::{FromRow, Row};
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind, tenant_id FROM item WHERE id = ANY($1)"
        )
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch items by id")?;
        rows.iter()
            .map(|row| -> Result<(Self, Uuid)> {
                let tenant: Uuid = row.try_get("tenant_id").context("item tenant")?;
                Ok((Self::from_row(row).context("item row")?, tenant))
            })
            .collect()
    }

    /// Find every item whose id is in `ids`, in one query. Missing ids are
    /// simply absent from the result.
    pub async fn find_by_ids(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE id = ANY($1){}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch items by id")
    }

    /// List items by content type.
    pub async fn list_by_type(pool: &PgPool, item_type: &str) -> Result<Vec<Self>> {
        let items = sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE type = $1 AND {kind}{tenant} ORDER BY created DESC",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_type)
        .fetch_all(pool)
        .await
        .context("failed to list items by type")?;

        Ok(items)
    }

    /// The content an author wrote, newest first, at any status and on any
    /// stage. What the author made of any other kind is
    /// [`Self::list_owned_by`]'s.
    pub async fn list_by_author(pool: &PgPool, author_id: Uuid) -> Result<Vec<Self>> {
        let items = sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE author_id = $1 AND {kind}{tenant} ORDER BY created DESC",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .fetch_all(pool)
        .await
        .context("failed to list items by author")?;

        Ok(items)
    }

    /// Every item an account owns, of every kind but comments (which have
    /// writes of their own, [`super::Comment::list_by_author`]) and menu links
    /// (which are the site's and stay when an account goes): what cancelling the
    /// account unpublishes, media included. Not a listing.
    pub async fn list_owned_by(pool: &PgPool, author_id: Uuid) -> Result<Vec<Self>> {
        sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE author_id = $1 AND {alone}{tenant} ORDER BY created DESC",
            alone = crate::content::kind::standalone_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .fetch_all(pool)
        .await
        .context("failed to list the items an account owns")
    }

    /// How many content items an author has, at any status and on any stage.
    pub async fn count_by_author(pool: &PgPool, author_id: Uuid) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM item WHERE author_id = $1 AND {kind}{tenant}",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .fetch_one(pool)
        .await
        .context("failed to count items by author")?;

        Ok(count)
    }

    /// List published items (live stage only).
    pub async fn list_published(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Self>> {
        Self::list_published_in_groups(pool, None, limit, offset).await
    }

    /// Published Live items, newest first, restricted by `group`, a
    /// viewer's group predicate, when there is one (B401): the candidates
    /// of the MCP recent items listing.
    pub async fn list_published_in_groups(
        pool: &PgPool,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        let group = group
            .map(|g| format!(" AND {}", g.to_sql()))
            .unwrap_or_default();
        // A fixed statement and the group predicate, whose names and ids the
        // query builder escaped: no request input reaches the text.
        sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
                    promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
                    comment_mode, kind \
             FROM item WHERE status = 1 AND stage_id = $1 AND {kind}{tenant}{group} \
             ORDER BY sticky DESC, created DESC LIMIT $2 OFFSET $3",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(LIVE_STAGE_ID)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list published items")
    }

    /// List published items promoted to the front page (live stage only).
    ///
    /// Selects on `promote` in SQL rather than filtering a page of published
    /// items in memory. Filtering a fixed page is wrong at any page size: a
    /// promoted item that sits behind that many newer published items is
    /// simply never seen, however many promoted items the site has.
    pub async fn list_promoted(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Self>> {
        Ok(Self::list_promoted_counted(pool, limit, offset)
            .await?
            .into_iter()
            .map(|p| p.item)
            .collect())
    }

    /// [`Self::list_promoted`], each item with its stored comment count, in
    /// the same statement. Read in the order of `idx_item_content_promoted`, whose
    /// last key, the id, keeps items of one second in one order.
    pub async fn list_promoted_counted(
        pool: &PgPool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Promoted>> {
        let items = sqlx::query_as::<_, Promoted>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind, {count} AS comment_count FROM item WHERE status = 1 AND promote = 1 AND stage_id = $1 AND {kind}{tenant} ORDER BY sticky DESC, created DESC, id DESC LIMIT $2 OFFSET $3",
            count = crate::aggregate::comment_count_sql("item"),
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(LIVE_STAGE_ID)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list promoted items")?;

        Ok(items)
    }

    /// Create a new item with initial revision.
    pub async fn create(pool: &PgPool, input: CreateItem) -> Result<Self> {
        Self::create_with_file_refs(
            pool,
            input,
            &crate::content::item_alias::AliasWrite::Keep,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &NewMedia::default(),
        )
        .await
    }

    /// [`Self::create`], also writing the item's file references (and promoting
    /// the files they name) in the same transaction when `refs` is given. See
    /// [`crate::content::file_refs`]. `created` sets the authored on time;
    /// `None` is now. `group` writes a new group's counts and creator
    /// membership in the same transaction. The row's side effects (its unique
    /// claims, [`crate::content::item_write::apply_row_effects`]) are written
    /// in it too, after `adoption` gives the files its `File` values attach a
    /// media item each ([`crate::content::media::adopt_files`]). `place` is where
    /// an item of a placed kind is; a menu is held until the item is stored.
    /// `uploads` are the media items made with it, written before it.
    ///
    /// # Errors
    ///
    /// [`crate::content::InvalidFieldValues`] when a unique value is another
    /// item's, or a statement's failure; nothing is written either way.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    pub(crate) async fn create_with_file_refs(
        pool: &PgPool,
        input: CreateItem,
        alias: &crate::content::item_alias::AliasWrite,
        refs: Option<&crate::content::file_refs::FileReferences>,
        created: Option<i64>,
        moderation_state: Option<&str>,
        group: Option<&crate::group::GroupSeed>,
        retention_days: Option<i32>,
        adoption: Option<crate::content::media::Adoption<'_>>,
        place: Option<Place<'_>>,
        uploads: &NewMedia<'_>,
    ) -> Result<Self> {
        let item_id = Uuid::now_v7();
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        if let Some(Place::Menu(menu, write)) = place {
            if write.make_menu {
                let site = crate::tenant_scope::write_tenant();
                super::menu_link_store::hold_menus(&mut tx, site, &[menu]).await?;
            } else {
                crate::content::menu_link_kind::hold_menu(&mut tx, menu).await?;
            }
        }
        if !uploads.is_empty() {
            // The menus of the item's own address come before any row, and the
            // media items are rows.
            alias.hold_menus_for_new(&mut tx).await?;
            uploads.write(&mut tx).await?;
        }
        let led = Self::create_in(
            &mut tx,
            item_id,
            input,
            alias,
            refs,
            created,
            moderation_state,
            group,
            retention_days,
            adoption,
            place,
        )
        .await?;
        tx.commit().await.context("failed to commit transaction")?;
        if led {
            crate::models::MenuLink::led();
        }

        // Fetch and return the created item
        Self::find_by_id(pool, item_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to fetch created item"))
    }

    /// [`Self::create_with_file_refs`] as item `item_id` in the caller's
    /// transaction, for a write that names the new item in the same one. Says
    /// whether menu links may lead to it now, by its address: the caller then calls
    /// [`super::MenuLink::led`] once the transaction commits.
    ///
    /// # Errors
    ///
    /// As [`Self::create_with_file_refs`]; the caller rolls back.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    pub(crate) async fn create_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        item_id: Uuid,
        mut input: CreateItem,
        alias: &crate::content::item_alias::AliasWrite,
        refs: Option<&crate::content::file_refs::FileReferences>,
        created: Option<i64>,
        moderation_state: Option<&str>,
        group: Option<&crate::group::GroupSeed>,
        retention_days: Option<i32>,
        adoption: Option<crate::content::media::Adoption<'_>>,
        place: Option<Place<'_>>,
    ) -> Result<bool> {
        let mut led_anew = false;
        if let (Some(Place::Menu(_, write)), Some(fields)) = (&place, &mut input.fields) {
            super::menu_link_store::keep_own_keys(None, fields);
            led_anew = write.settle(tx, None, fields).await?;
        }
        // The menus of the links its address leads here, before any row.
        let led = alias.hold_menus_for_new(tx).await?;
        let now = chrono::Utc::now().timestamp();
        let revision_id = Uuid::now_v7();
        let (host, thread, menu, category) = match place {
            Some(Place::Host(host, thread)) => (Some(host), Some(thread), None, None),
            Some(Place::Menu(menu, _)) => (None, None, Some(menu), None),
            Some(Place::Category(category)) => (None, None, None, Some(category)),
            None => (None, None, None, None),
        };

        // Insert item (without current_revision_id first)
        let row_stage: Uuid = sqlx::query_scalar(
            r#"
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, tenant_id, retention_days, host_id, thread, menu_name, category_id)
            VALUES ($1, NULL, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                    COALESCE($11, (SELECT tag_id FROM stage_config WHERE is_default), $14),
                    $12, $13, $15,
                    CASE WHEN $17::uuid IS NULL AND $19::text IS NULL AND $20::text IS NULL THEN
                        COALESCE($16, (SELECT data_retention_days FROM users WHERE id = $4))
                    END, $17, $18, $19, $20)
            RETURNING stage_id
            "#,
        )
        .bind(item_id)
        .bind(&input.item_type)
        .bind(&input.title)
        .bind(input.author_id)
        .bind(input.status.unwrap_or(1))
        .bind(created.unwrap_or(now))
        .bind(now)
        .bind(input.promote.unwrap_or(0))
        .bind(input.sticky.unwrap_or(0))
        .bind(input.fields.clone().unwrap_or(serde_json::json!({})))
        // No stage given: the stage marked default, resolved inside this one
        // INSERT (no extra round trip), and Live if somehow none is marked.
        // `uq_stage_is_default` keeps the subquery to one row.
        .bind(input.stage_id)
        // Routes should always provide the resolved language; "en" is a last-resort safety net.
        .bind(input.language.as_deref().unwrap_or("en"))
        // New items are their own group (item_group_id = item_id)
        .bind(item_id)
        .bind(LIVE_STAGE_ID)
        // The request's site, or the default tenant outside a `host` request.
        .bind(crate::tenant_scope::write_tenant())
        // `None` takes the author's own default, `users.data_retention_days`.
        .bind(retention_days)
        // A comment's host and thread key. It is kept as long as its host is:
        // its author's default is for the items they write.
        .bind(host)
        .bind(thread)
        // A menu link's menu. It is kept until somebody deletes it, whatever its
        // author's default is: it is the site's.
        .bind(menu)
        // A tag's category (BG11 part 12). A tag is the site's too, so it has no
        // retention either.
        .bind(category)
        .fetch_one(&mut **tx)
        .await
        .context("failed to insert item")?;

        // The new item's address, which its first revision records.
        let recorded = crate::content::item_alias::write(
            tx,
            crate::content::item_alias::Holder {
                id: item_id,
                language: input.language.as_deref().unwrap_or("en"),
                row_stage,
                pending: None,
                revision: revision_id,
                by: Some(input.author_id),
            },
            alias,
        )
        .await?;

        // Insert initial revision
        sqlx::query(
            r#"
            INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, moderation_state, tenant_id, retention_days, alias)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, (SELECT tenant_id FROM item WHERE id = $2),
                    (SELECT retention_days FROM item WHERE id = $2),
                    COALESCE($10, item_alias_value($2, NULL)))
            "#,
        )
        .bind(revision_id)
        .bind(item_id)
        .bind(input.author_id)
        .bind(&input.title)
        .bind(input.status.unwrap_or(1))
        .bind(input.fields.clone().unwrap_or(serde_json::json!({})))
        .bind(now)
        .bind(input.log.as_deref().unwrap_or("Initial revision"))
        .bind(moderation_state)
        .bind(recorded)
        .execute(&mut **tx)
        .await
        .context("failed to insert initial revision")?;

        // Update item with current_revision_id
        sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
            .bind(revision_id)
            .bind(item_id)
            .execute(&mut **tx)
            .await
            .context("failed to update item with revision id")?;

        if let Some(group) = group {
            group.write(tx, item_id).await?;
        }
        let fields = input.fields.unwrap_or_else(|| serde_json::json!({}));
        let row = crate::content::item_write::ItemRow {
            id: item_id,
            item_type: &input.item_type,
            fields: &fields,
            menu,
        };
        if let (Some(adoption), Some(refs)) = (adoption, refs) {
            adoption.run(tx, row, refs).await?;
        }
        crate::content::item_write::apply_row_effects(
            tx,
            None,
            Some(row),
            crate::content::item_write::WriteStage::Row,
        )
        .await?;
        if led_anew {
            super::menu_link_store::refuse_drawn_path(
                tx,
                item_id,
                super::menu_link_store::Checks::All,
            )
            .await?;
        }

        Ok(led)
    }

    /// Update an item and create a new revision.
    pub async fn update(
        pool: &PgPool,
        id: Uuid,
        author_id: Uuid,
        input: UpdateItem,
    ) -> Result<Option<Self>> {
        Self::update_with_file_refs(
            pool,
            id,
            author_id,
            input,
            &crate::content::item_alias::AliasWrite::Keep,
            None,
            None,
            None,
            None,
            None,
            None,
            HeldFirst::Nothing,
            &NewMedia::default(),
            None,
        )
        .await
    }

    /// The item row `id`, locked `FOR UPDATE` in the caller's transaction:
    /// every write of the item that builds on what is stored reads it here
    /// first, so two writes of one item are serialized and the second builds
    /// on what the first wrote. `None` when the request's site has no such
    /// item.
    pub(crate) async fn lock_row(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<Option<Self>> {
        sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
             comment_mode, kind FROM item WHERE id = $1{} FOR UPDATE",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_optional(conn)
        .await
        .context("failed to lock the item row")
    }

    /// [`Self::update`], also rewriting the item's file references (and
    /// promoting the files they name) in the same transaction when `refs` is
    /// given. See [`crate::content::file_refs`]. The row's side effects (its
    /// unique claims, [`crate::content::item_write::apply_row_effects`]) are
    /// written in the same transaction, after `adoption` gives the files its
    /// `File` values attach a media item each
    /// ([`crate::content::media::adopt_files`]).
    ///
    /// The item row is locked as the transaction's first statement, but for what
    /// `first` names, and the update is built over it, not over a copy read earlier. With `check`,
    /// the write is judged again over the locked row's title and fields
    /// ([`crate::content::item_checks::LockedCheck::run`]) and rolled back on
    /// a refusal.
    ///
    /// With [`HeldFirst::Menu`], the item is a menu link, and its menu is locked
    /// before its row ([`crate::content::menu_tree`]). Without, a menu link whose
    /// menu another write holds is written again from the start with it. So is an
    /// item whose address turns out to change once it is locked, the menus first.
    ///
    /// `uploads` are the media items made with the save, written once those are
    /// held: a new row refers to its author. `write` is what the save of a menu link
    /// asks for besides its fields.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    pub(crate) async fn update_with_file_refs(
        pool: &PgPool,
        id: Uuid,
        author_id: Uuid,
        input: UpdateItem,
        alias: &crate::content::item_alias::AliasWrite,
        refs: Option<&crate::content::file_refs::FileReferences>,
        moderation_state: Option<&str>,
        decided_on: Option<&DecidedOn>,
        check: Option<&crate::content::item_checks::LockedCheck>,
        adoption: Option<crate::content::media::Adoption<'_>>,
        expected: Option<Uuid>,
        first: HeldFirst<'_>,
        uploads: &NewMedia<'_>,
        write: Option<&super::menu_link_store::LinkWrite>,
    ) -> Result<Option<Self>> {
        let mut input = input;
        let mut link = matches!(first, HeldFirst::Menu);
        let mut sure = false;
        let (tx, found) = loop {
            let mut tx = pool.begin().await.context("failed to start transaction")?;
            let menu = if link {
                crate::content::menu_tree::lock_menu_of_link(&mut tx, id, false)
                    .await?
                    .unwrap_or_default()
            } else {
                None
            };
            // The menus of the links that go with the page, or that its new address
            // leads here; then the account, as whoever deletes it takes the two.
            let held = alias
                .hold_menus(&mut tx, id, input.stage_id.is_none(), sure)
                .await?;
            first
                .hold_account(&mut tx, author_id, alias.addresses_change())
                .await?;
            uploads.write(&mut tx).await?;
            let written = Self::update_in(
                &mut tx,
                id,
                author_id,
                input,
                alias,
                refs,
                moderation_state,
                decided_on,
                check,
                adoption,
                expected,
                menu.as_deref(),
                write,
                Some(held),
            )
            .await;
            match written {
                Ok(found) => break (tx, found),
                // A menu another write holds, or may: again, the menus first. The
                // rollback frees the row it waits for.
                Err(e) if !(link && sure) => {
                    match e.downcast::<crate::content::menu_tree::MenuNotHeld<UpdateItem>>() {
                        Ok(crate::content::menu_tree::MenuNotHeld(again)) => {
                            tx.rollback().await.context("failed to roll back")?;
                            input = again;
                            link = true;
                            sure = true;
                        }
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        };
        if !found {
            return Ok(None);
        }
        tx.commit().await.context("failed to commit transaction")?;
        // A menu label mirrors its target's title, and a stage move took the
        // item's aliases and menu links with it.
        crate::menu::invalidate_config_menus();

        // Return updated item
        Self::find_by_id(pool, id).await
    }

    /// [`Self::update_with_file_refs`] in the caller's transaction; `false`
    /// when the request's site has no such item. The caller invalidates the
    /// navigation cache once the transaction commits. With `expected`, the
    /// locked row's current revision must be that one. `menu` is a menu link's
    /// menu, which the caller has locked ([`crate::content::menu_tree`]), and
    /// `write` what the save of one asks for besides its fields.
    ///
    /// # Errors
    ///
    /// As [`Self::update_with_file_refs`], and [`RevisionChanged`]; the caller
    /// rolls back. Without `menu`, a menu link whose menu another write holds
    /// is `MenuNotHeld` (`content::menu_tree`), carrying `input` back. So is an
    /// address the item no longer has once it is locked. `held` is what
    /// [`AliasWrite::hold_menus`] said when the caller asked it; it is asked here
    /// when `None`.
    ///
    /// [`AliasWrite::hold_menus`]: crate::content::item_alias::AliasWrite::hold_menus
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    pub(crate) async fn update_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
        author_id: Uuid,
        input: UpdateItem,
        alias: &crate::content::item_alias::AliasWrite,
        refs: Option<&crate::content::file_refs::FileReferences>,
        moderation_state: Option<&str>,
        decided_on: Option<&DecidedOn>,
        check: Option<&crate::content::item_checks::LockedCheck>,
        adoption: Option<crate::content::media::Adoption<'_>>,
        expected: Option<Uuid>,
        menu: Option<&str>,
        write: Option<&super::menu_link_store::LinkWrite>,
        held: Option<bool>,
    ) -> Result<bool> {
        let now = chrono::Utc::now().timestamp();
        let revision_id = Uuid::now_v7();

        // The menus of the links that go with the page, or that its new address
        // leads here, before the page.
        let held = match held {
            Some(held) => held,
            None => {
                alias
                    .hold_menus(tx, id, input.stage_id.is_none(), false)
                    .await?
            }
        };
        let Some(current) = Self::lock_row(tx, id).await? else {
            return Ok(false);
        };
        // With no menu held the address stays, read once more under the lock.
        let kept = if held {
            None
        } else {
            let kept = alias.unchanged(tx, id).await?;
            if kept.is_none() {
                return Err(crate::content::menu_tree::MenuNotHeld(input).into());
            }
            kept
        };
        // A menu link whose writer did not lock its menu first is checked
        // under the lock all the same, taken now without waiting: a write that
        // holds it may wait for this row (`content::menu_tree`). When one
        // does, the writer starts again with the menu locked first.
        let unlocked_menu = match menu {
            None if current.kind == crate::content::kind::MENU_LINK_CODE => {
                match crate::content::menu_tree::lock_menu_of_link(tx, id, true).await? {
                    Ok(menu) => menu,
                    Err(()) => {
                        return Err(crate::content::menu_tree::MenuNotHeld(input).into());
                    }
                }
            }
            _ => None,
        };
        let menu = menu.or(unlocked_menu.as_deref());
        Self::unmoved(tx, id, decided_on).await?;
        Self::still_at(expected, current.current_revision_id, decided_on)?;
        if let Some(check) = check {
            check
                .run(
                    tx,
                    input.fields.as_ref(),
                    input.title.as_deref(),
                    input.status,
                    &current.fields,
                    &current.title,
                    current.status,
                )
                .await?;
        }

        // Each top level value the input leaves `None` keeps the stored one.
        // `fields` is replaced whole when given: the caller has already built
        // the complete map (a form save starts from the stored fields, see
        // `content::submission::build_item_fields`).
        // What the row held, for the side effects of what it now holds: its
        // field map only when the input replaces it.
        let item_type = current.item_type;
        let mut led_anew = false;
        let (fields, replaced) = match input.fields {
            Some(mut fields) => {
                if current.kind == crate::content::kind::MENU_LINK_CODE {
                    super::menu_link_store::keep_own_keys(Some(&current.fields), &mut fields);
                    if let Some(write) = write {
                        led_anew = write
                            .settle(tx, Some((id, &current.fields)), &mut fields)
                            .await?;
                    }
                }
                (fields, Some(current.fields))
            }
            None => (current.fields, None),
        };
        let title = input.title.unwrap_or(current.title);
        let status = input.status.unwrap_or(current.status);
        let promote = input.promote.unwrap_or(current.promote);
        let sticky = input.sticky.unwrap_or(current.sticky);
        let log = input.log;
        let stage_id = input.stage_id.unwrap_or(current.stage_id);
        let item_author = input.author_id.unwrap_or(current.author_id);
        let created = input.created.unwrap_or(current.created);

        // The item's address on its own stage, which the revision records.
        let recorded = match kept {
            Some(kept) => Some(kept),
            None => {
                crate::content::item_alias::write(
                    tx,
                    crate::content::item_alias::Holder {
                        id,
                        language: &current.language,
                        row_stage: current.stage_id,
                        pending: None,
                        revision: revision_id,
                        by: Some(author_id),
                    },
                    alias,
                )
                .await?
            }
        };

        // Create new revision FIRST (before updating item to point to it)
        sqlx::query(
            r#"
            INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, moderation_state, tenant_id, retention_days, alias)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, (SELECT tenant_id FROM item WHERE id = $2),
                    (SELECT retention_days FROM item WHERE id = $2),
                    COALESCE($10, item_alias_value($2, NULL)))
            "#,
        )
        .bind(revision_id)
        .bind(id)
        .bind(author_id)
        .bind(&title)
        .bind(status)
        .bind(&fields)
        .bind(now)
        .bind(log)
        .bind(moderation_state)
        .bind(recorded)
        .execute(&mut **tx)
        .await
        .context("failed to insert revision")?;

        // Update item with reference to new revision
        sqlx::query(AssertSqlSafe(format!(
            r#"
            UPDATE item SET
                title = $1,
                status = $2,
                changed = $3,
                promote = $4,
                sticky = $5,
                fields = $6,
                current_revision_id = $7,
                stage_id = $9,
                author_id = $10,
                created = $11
            WHERE id = $8{tenant}
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(&title)
        .bind(status)
        .bind(now)
        .bind(promote)
        .bind(sticky)
        .bind(&fields)
        .bind(revision_id)
        .bind(id)
        .bind(stage_id)
        .bind(item_author)
        .bind(created)
        .execute(&mut **tx)
        .await
        .context("failed to update item")?;

        // A stage move takes the item's URL aliases and menu links on the old
        // stage with it, in this transaction, through the stage publish code
        // narrowed to this item.
        if stage_id != current.stage_id {
            crate::stage::move_dependents(tx, current.stage_id, stage_id, Some(id)).await?;
            crate::content::item_write::move_claims(tx, &[id], current.stage_id, stage_id).await?;
            crate::content::references::move_rows(tx, &[id], current.stage_id, stage_id).await?;
        }

        // What decides whether the row is listed under its tags, before and
        // after: a write that moves none of it and no field rewrites nothing.
        let listing = (
            crate::content::item_write::Listing {
                status: current.status,
                stage_id: current.stage_id,
                created: current.created,
            },
            crate::content::item_write::Listing {
                status,
                stage_id,
                created,
            },
        );
        let row = crate::content::item_write::ItemRow {
            id,
            item_type: &item_type,
            fields: &fields,
            menu,
        };
        if let (Some(adoption), Some(refs)) = (adoption, refs) {
            adoption.run(tx, row, refs).await?;
        }
        crate::content::item_write::apply_row_effects_listed(
            tx,
            Some(crate::content::item_write::ItemRow {
                id,
                item_type: &item_type,
                fields: replaced.as_ref().unwrap_or(&fields),
                menu,
            }),
            Some(row),
            crate::content::item_write::WriteStage::Row,
            Some(listing),
        )
        .await?;
        if led_anew {
            super::menu_link_store::refuse_drawn_path(tx, id, super::menu_link_store::Checks::All)
                .await?;
        }

        Ok(true)
    }

    /// Set `comment_mode` directly: no revision, as `promote` and `sticky`
    /// are not revisioned either (B239). `None` stores `NULL`, clearing the
    /// override back to `inherit`. `false` when no row matched.
    pub async fn set_comment_mode(pool: &PgPool, id: Uuid, mode: Option<&str>) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "UPDATE item SET comment_mode = $1 WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(mode)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to set the item's comment mode")?;
        Ok(result.rows_affected() > 0)
    }

    /// Set the item's retention window: it is deleted that many days after
    /// its `created` time. `None` clears it (kept indefinitely). Not
    /// revisioned: revisions made later copy it, ones already made keep what
    /// they were written with. `false` when no row matched.
    pub async fn set_retention(pool: &PgPool, id: Uuid, days: Option<i32>) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "UPDATE item SET retention_days = $1 WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(days)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to set the item's retention")?;
        Ok(result.rows_affected() > 0)
    }

    /// Whether `id` is still past its retention window at `now`: read again
    /// just before a delete, so an edit that cleared or extended the window
    /// since the batch was selected keeps the item.
    pub async fn is_expired(pool: &PgPool, id: Uuid, now: i64) -> Result<bool> {
        let expired: Option<bool> = sqlx::query_scalar(
            "SELECT retention_days IS NOT NULL \
                    AND created + retention_days::bigint * 86400 <= $2 \
             FROM item WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .fetch_optional(pool)
        .await
        .context("failed to recheck the item's expiry")?;
        Ok(expired.unwrap_or(false))
    }

    /// `(id, tenant id)` of items whose retention window has passed at `now`
    /// (a Unix timestamp), oldest expiry first, at most `limit`, leaving out
    /// the ids in `skip` (ones this run could not delete). An item with no
    /// `retention_days` is never listed. Reads the partial index on the expiry.
    pub async fn expired_ids(
        pool: &PgPool,
        now: i64,
        limit: i64,
        skip: &[Uuid],
    ) -> Result<Vec<(Uuid, Uuid)>> {
        sqlx::query_as(
            "SELECT id, tenant_id FROM item \
             WHERE retention_days IS NOT NULL \
               AND created + retention_days::bigint * 86400 <= $1 \
               AND id <> ALL($3) \
             ORDER BY created + retention_days::bigint * 86400, id \
             LIMIT $2",
        )
        .bind(now)
        .bind(limit)
        .bind(skip)
        .fetch_all(pool)
        .await
        .context("failed to find expired items")
    }

    /// `(item id, revision id, the item's site)` of past revisions whose own
    /// retention window has passed at `now`, at most `limit`, leaving out `skip`.
    /// A revision that is its item's current one, or a stage's pending one, is
    /// never listed, nor is the latest: a draft that waits beside the current
    /// one is what somebody works on, not a past revision.
    pub async fn expired_revisions(
        pool: &PgPool,
        now: i64,
        limit: i64,
        skip: &[Uuid],
    ) -> Result<Vec<(Uuid, Uuid, Uuid)>> {
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT r.item_id, r.id, i.tenant_id FROM item_revision r \
             JOIN item i ON i.id = r.item_id \
             WHERE r.retention_days IS NOT NULL \
               AND r.created + r.retention_days::bigint * 86400 <= $1 \
               AND r.id IS DISTINCT FROM i.current_revision_id \
               AND NOT EXISTS (SELECT 1 FROM stage_item_revision s WHERE s.revision_id = r.id) \
               AND r.id <> ALL($3) \
               AND (i.current_revision_id IS NULL OR r.id IS DISTINCT FROM {latest}) \
             ORDER BY r.created + r.retention_days::bigint * 86400, r.id \
             LIMIT $2",
            latest = latest_version_sql("i.id")
        )))
        .bind(now)
        .bind(limit)
        .bind(skip)
        .fetch_all(pool)
        .await
        .context("failed to find expired revisions")
    }

    /// Delete an item, all its revisions and its translations.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        Ok(Self::delete_with_translations(pool, id).await?.is_some())
    }

    /// [`Self::delete`], saying which items it changed besides: the translations
    /// that went with it and, for a menu link, the links moved from under it to
    /// its parent ([`crate::content::menu_tree::move_children`]). `None` when
    /// there was no item.
    pub(crate) async fn delete_with_translations(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<Vec<Uuid>>> {
        let mut tx = pool.begin().await.context("failed to start item delete")?;
        let deleted = Self::delete_taking_in(&mut tx, id).await?;
        if deleted.is_none() {
            // No item: leave whatever else had its path alone.
            tx.rollback()
                .await
                .context("failed to roll back item delete")?;
            return Ok(None);
        }
        tx.commit().await.context("failed to commit item delete")?;
        crate::menu::invalidate_config_menus();

        Ok(deleted)
    }

    /// Delete an item inside the caller's transaction, with what points at it:
    /// its URL aliases, the menu links to its `/item/{id}` path or to any of
    /// those aliases. Revisions, file
    /// references and the item's translations, with their revisions, go by
    /// `ON DELETE CASCADE`. The caller invalidates the
    /// navigation cache once the transaction commits.
    ///
    /// A menu link's menu is locked by its first statement, before any item
    /// row, and the links under it move to its parent
    /// ([`crate::content::menu_tree`]): every writer that deletes one by id
    /// (`ItemService`, `trovato import`, config import) does so here.
    pub async fn delete_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        Ok(Self::delete_taking_in(tx, id).await?.is_some())
    }

    /// [`Self::delete_in`], saying which items it changed besides, as
    /// [`Self::delete_with_translations`] does: the translations that went
    /// with the item and, for a menu link, the links moved from under it.
    /// `None` when the request's site has no such item.
    pub(crate) async fn delete_taking_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<Option<Vec<Uuid>>> {
        let source = format!("/item/{id}");
        // This site's aliases only: another site's alias naming this item's
        // path must not take this site's menu links at its own path with it.
        // In the same statement, before any item row, a menu link's menu is
        // locked (`content::menu_tree`): the links under it move to its parent
        // below.
        let (mut paths, _): (Vec<String>, i64) = sqlx::query_as(AssertSqlSafe(format!(
            "WITH {} SELECT ARRAY(SELECT alias FROM url_alias WHERE source = $1{}), \
             (SELECT count(*) FROM held)",
            crate::content::menu_tree::hold_menu_of_deleted_cte(None),
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(&source)
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .context("failed to load item aliases")?;
        paths.push(source.clone());

        crate::models::MenuLink::delete_to_in(tx, &[id], &paths, crate::tenant_scope::tenant())
            .await?;
        crate::models::UrlAlias::delete_by_source_in(tx, &source).await?;

        // Its translations go by the cascade. Read once the item is locked:
        // none is added after that.
        let menu: Option<Option<String>> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT menu_name FROM item WHERE id = $1{} FOR UPDATE",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .context("failed to lock the item to delete")?;
        let mut translations = Self::ids(crate::stage::hosted::of(tx, id, true).await?);
        // A menu link's links move to its parent.
        if let Some(Some(menu)) = menu {
            translations.extend(crate::content::menu_tree::move_children(tx, id, &menu).await?);
        }

        // It leaves the counts first, in this transaction.
        let freed = crate::aggregate::release(tx, &[id]).await?;
        // The tags it was a parent of (BG11 part 12), read in the statement's
        // own snapshot, before the cascade takes their edges.
        let (deleted, children): (bool, Vec<Uuid>) = sqlx::query_as(AssertSqlSafe(format!(
            "WITH gone AS (DELETE FROM item WHERE id = $1{} RETURNING id) \
             SELECT EXISTS (SELECT 1 FROM gone), \
                    ARRAY(SELECT tag_id FROM item_tag_parent WHERE parent_id = $1)",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .context("failed to delete item")?;
        if deleted {
            // Its comments went with it, and their counts go too.
            crate::content::comment_kind::release_hosts(tx, &[id]).await?;
            // Its children lose it as a parent, in their field too.
            if !children.is_empty() {
                crate::content::tag_kind::forget_parent(tx, &children).await?;
            }
        }
        freed.recount(tx).await?;

        Ok(deleted.then_some(translations))
    }

    /// The ids of the translations of item `id`.
    pub(crate) async fn translation_ids(pool: &PgPool, id: Uuid) -> Result<Vec<Uuid>> {
        let mut conn = pool.acquire().await?;
        Ok(Self::ids(
            crate::stage::hosted::of(&mut conn, id, false).await?,
        ))
    }

    /// The ids of items with their versions.
    fn ids(of: Vec<(Uuid, Option<Uuid>)>) -> Vec<Uuid> {
        of.into_iter().map(|(id, _)| id).collect()
    }

    /// The item's Live history, newest first: every revision made on Live
    /// and every stage revision a publish made current. A stage's revisions
    /// are its own until then (B441).
    pub async fn get_revisions(pool: &PgPool, item_id: Uuid) -> Result<Vec<ItemRevision>> {
        // Every column the struct declares. `change_summary` and `ai_generated`
        // were added to `ItemRevision` and to the table (migrations
        // 20260330000004/5) and these two lists were not: `FromRow` wants a
        // column per field, so both of them failed at runtime for every caller,
        // which is why the revision list page answered 500 to everybody.
        let revisions = sqlx::query_as::<_, ItemRevision>(AssertSqlSafe(format!(
            "SELECT id, item_id, author_id, title, status, fields, created, log, \
             change_summary, ai_generated, moderation_state FROM item_revision WHERE item_id = $1 \
             AND {live}{tenant} ORDER BY created DESC, id DESC",
            live = LIVE_HISTORY,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_id)
        .fetch_all(pool)
        .await
        .context("failed to fetch revisions")?;

        Ok(revisions)
    }

    /// Delete revision `revision_id` of item `item_id`, unless it is the item's
    /// current revision or a stage's pending one (B441: a stage discards its
    /// own). `false` when no row matched: another item's revision, a revision
    /// already gone, the current one or a pending one.
    pub async fn delete_revision(pool: &PgPool, item_id: Uuid, revision_id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM item_revision WHERE id = $1 AND item_id = $2 \
             AND id IS DISTINCT FROM (SELECT current_revision_id FROM item WHERE id = $2) \
             AND NOT EXISTS (SELECT 1 FROM stage_item_revision WHERE revision_id = $1){}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(revision_id)
        .bind(item_id)
        .execute(pool)
        .await
        .context("failed to delete revision")?;
        Ok(result.rows_affected() == 1)
    }

    /// The item's latest revision in its Live history ([`Self::get_revisions`]):
    /// the newest by when it reached Live (a published stage revision by when
    /// it was published, any other by when it was made), within a second by
    /// the time ordered publish id or revision id. On a
    /// moderated item it can be newer than the current revision (a draft ahead
    /// of the published one); a Live revision older than a stage revision
    /// published after it never is.
    ///
    /// Two bounded reads, whatever the length of the item's history: its
    /// newest revision made on Live (`item_revision_live_latest`, which holds
    /// no stage revision, published or not) and its newest published stage
    /// revision; the newer of the two is the latest.
    pub async fn latest_revision<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        item_id: Uuid,
    ) -> Result<Option<ItemRevision>> {
        sqlx::query_as::<_, ItemRevision>(AssertSqlSafe(Self::latest_revision_sql()))
            .bind(item_id)
            .fetch_optional(executor)
            .await
            .context("failed to fetch the latest revision")
    }

    /// The statement [`Self::latest_revision`] runs, with the item id as `$1`:
    /// public so its plan can be examined as it is run.
    pub fn latest_revision_sql() -> String {
        format!(
            "SELECT r.id, r.item_id, r.author_id, r.title, r.status, r.fields, r.created, r.log, \
             r.change_summary, r.ai_generated, r.moderation_state FROM ({newest}) w \
             JOIN item_revision r ON r.id = w.rid WHERE r.item_id = $1{tenant} \
             ORDER BY w.at DESC, w.ord DESC LIMIT 1",
            newest = NEWEST_LIVE_HISTORY.replace("{item}", "$1"),
            tenant = crate::tenant_scope::sql_filter("r.tenant_id")
        )
    }

    /// Record a revision of item `id` that the item row does not take: a
    /// draft ahead of the published revision visitors keep seeing. Returns the
    /// revision's id.
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_forward_revision(
        pool: &PgPool,
        id: Uuid,
        author_id: Uuid,
        title: &str,
        fields: &serde_json::Value,
        log: Option<&str>,
        moderation_state: &str,
    ) -> Result<Uuid> {
        Self::insert_forward_revision_checked(
            pool,
            id,
            author_id,
            Some(title),
            Some(fields.clone()),
            log,
            moderation_state,
            None,
            None,
            None,
            &crate::content::item_alias::AliasWrite::Keep,
            HeldFirst::Nothing,
            &NewMedia::default(),
        )
        .await
    }

    /// Whether the locked item is still at revision `expected`, for a save
    /// decided on it: that is its current revision, `current`, and on a
    /// moderated type no draft is ahead of it, which the save would build on.
    fn still_at(
        expected: Option<Uuid>,
        current: Option<Uuid>,
        decided_on: Option<&DecidedOn>,
    ) -> Result<(), RevisionChanged> {
        if expected.is_some()
            && (current != expected || decided_on.is_some_and(|d| d.latest != expected))
        {
            return Err(RevisionChanged);
        }
        Ok(())
    }

    /// Lock the item row `id` (`FOR UPDATE`) in the caller's transaction, as
    /// its own statement: `false` when the request's site has no such item.
    ///
    /// A revision or stage pointer the save builds on is read by the next
    /// statement, which at `READ COMMITTED` takes its snapshot once the lock
    /// is granted, so it sees whatever the writer that held the lock committed.
    /// Read in the locking statement itself, it would come from the snapshot
    /// taken before the wait: a revision writer does not change the item row,
    /// so nothing would make PostgreSQL read it again.
    async fn lock_item_row(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<bool> {
        let locked: Option<i32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT 1 FROM item WHERE id = $1{} FOR UPDATE",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_optional(conn)
        .await
        .context("failed to lock the item row")?;
        Ok(locked.is_some())
    }

    /// The moderation state revision `id` records, `None` when it records none
    /// or there is no such revision.
    pub(crate) async fn revision_state<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        id: Option<Uuid>,
    ) -> Result<Option<String>> {
        let state: Option<Option<String>> =
            sqlx::query_scalar("SELECT moderation_state FROM item_revision WHERE id = $1")
                .bind(id)
                .fetch_optional(executor)
                .await
                .context("failed to read a revision's moderation state")?;
        Ok(state.flatten())
    }

    /// Record the words item `id` holds as a version, and make it current,
    /// when no version holds them: the item has no current version, or its
    /// title or fields are not that version's. For a writer that is about to
    /// overwrite the row, whose lock the caller holds. Nothing is written for
    /// any other item. Returns whether a version was.
    ///
    /// The database's `keep_item_words` decides, as it does for the repair of
    /// the items earlier imports left: a draft ahead of the current version
    /// stays ahead.
    pub(crate) async fn keep_words(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        log: &str,
    ) -> Result<bool> {
        let kept: i64 = sqlx::query_scalar("SELECT keep_item_words(ARRAY[$1], ARRAY[$2], $3, $4)")
            .bind(id)
            .bind(Uuid::now_v7())
            .bind(chrono::Utc::now().timestamp())
            .bind(log)
            .fetch_one(conn)
            .await
            .context("failed to keep the item's words as a version")?;
        Ok(kept > 0)
    }

    /// Record what the row of item `id` holds as a version in `state`, and
    /// make it current, whether or not a version holds those words: the last
    /// step of a write that changed the row. It sorts as
    /// [`Self::keep_words`]'s does.
    pub(crate) async fn record_words(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        log: &str,
        state: Option<&str>,
    ) -> Result<()> {
        sqlx::query("SELECT keep_item_words(ARRAY[$1], ARRAY[$2], $3, $4, TRUE, $5)")
            .bind(id)
            .bind(Uuid::now_v7())
            .bind(chrono::Utc::now().timestamp())
            .bind(log)
            .bind(state)
            .execute(conn)
            .await
            .context("failed to write the item's version")?;
        Ok(())
    }

    /// The latest revision of this item, for a write that says what the item is
    /// and starts from no draft: an import's.
    ///
    /// # Errors
    ///
    /// When the latest is a draft waiting beside the version the row holds.
    /// The write would put it behind a newer revision, unseen by whoever is
    /// working on it, by a transition the draft's own state may not have.
    pub(crate) async fn latest_unless_draft_waits(
        &self,
        conn: &mut sqlx::PgConnection,
    ) -> Result<Option<ItemRevision>> {
        let latest = Self::latest_revision(conn, self.id).await?;
        if let Some(draft) = latest
            .as_ref()
            .filter(|l| Some(l.id) != self.current_revision_id)
        {
            anyhow::bail!(
                "item {} has a draft waiting beside its current version, in the state '{}': \
                 publish it, or save the current version again, before changing the item here",
                self.id,
                draft.moderation_state.as_deref().unwrap_or("none")
            );
        }
        Ok(latest)
    }

    /// Write `draft`, a version that waits beside its item's current one, again
    /// as the newest: the last step of a write that put a new version in the
    /// row and is not about the draft. The draft goes on waiting, by whoever
    /// wrote it and in its state. `at` is the date of that new version. The
    /// caller holds the row locked.
    pub(crate) async fn keep_waiting(
        conn: &mut sqlx::PgConnection,
        draft: Uuid,
        at: i64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        log, ai_generated, moderation_state, source_revision_id, \
                                        tenant_id, retention_days) \
             SELECT $1, item_id, author_id, title, status, fields, $2, log, ai_generated, \
                    moderation_state, source_revision_id, tenant_id, retention_days \
             FROM item_revision WHERE id = $3",
        )
        .bind(Uuid::now_v7())
        .bind(at)
        .bind(draft)
        .execute(conn)
        .await
        .context("failed to keep a draft waiting")?;
        Ok(())
    }

    /// Whether item `id`, whose row the caller holds locked, is still the
    /// version a save was decided on. With `None` there is nothing to check.
    ///
    /// # Errors
    ///
    /// [`MovedSinceRead`] when it is not.
    async fn unmoved(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        decided_on: Option<&DecidedOn>,
    ) -> Result<()> {
        let Some(was) = decided_on else {
            return Ok(());
        };
        let (status, current, state): (i16, Option<Uuid>, Option<String>) = sqlx::query_as(
            "SELECT i.status, i.current_revision_id, r.moderation_state FROM item i \
             LEFT JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
        )
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .context("failed to read the row a save was decided on")?;
        let latest: Option<Uuid> = match was.stage {
            Some(stage) => {
                sqlx::query_scalar(
                    "SELECT revision_id FROM stage_item_revision \
                     WHERE item_id = $1 AND stage_id = $2",
                )
                .bind(id)
                .bind(stage)
                .fetch_optional(conn)
                .await
            }
            None => {
                sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT w.rid FROM ({}) w ORDER BY w.at DESC, w.ord DESC LIMIT 1",
                    NEWEST_LIVE_HISTORY.replace("{item}", "$1")
                )))
                .bind(id)
                .fetch_optional(conn)
                .await
            }
        }
        .context("failed to read the revision a save was decided on")?;
        let same = match was.stage {
            // A stage's first edit takes its state from the Live item. A
            // Live save that moves it nowhere is not this one's to see: the
            // stage records the base it read, and its publish finds the
            // conflict.
            Some(_) => {
                latest == was.latest
                    && (latest.is_some() || (status, &state) == (was.status, &was.base_state))
            }
            None => (status, current, latest) == (was.status, was.current, was.latest),
        };
        if same {
            Ok(())
        } else {
            Err(MovedSinceRead.into())
        }
    }

    /// [`Self::insert_forward_revision`] built over the revision it continues
    /// as read under the item's row lock: the latest revision of its Live
    /// history (the item row when it has none). `title` and `fields` the write
    /// leaves `None` are that revision's; with `check`, the write is judged
    /// again over its title and fields, and nothing is written on a refusal.
    /// `alias` is written on the item's row in the same transaction, after
    /// those checks: the draft's address is the item's at once, as before
    /// addresses were revision values, and a refusal writes neither.
    /// `uploads` are the media items made with the save, written once `first` is held.
    /// Of `first`, the account of a profile is held before the row; a menu link
    /// has no drafts. Returns the revision's id.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn insert_forward_revision_checked(
        pool: &PgPool,
        id: Uuid,
        author_id: Uuid,
        title: Option<&str>,
        fields: Option<serde_json::Value>,
        log: Option<&str>,
        moderation_state: &str,
        decided_on: Option<&DecidedOn>,
        check: Option<&crate::content::item_checks::LockedCheck>,
        expected: Option<Uuid>,
        alias: &crate::content::item_alias::AliasWrite,
        first: HeldFirst<'_>,
        uploads: &NewMedia<'_>,
    ) -> Result<Uuid> {
        let revision_id = Uuid::now_v7();
        let mut sure = false;
        let (mut tx, row, addressed) = loop {
            let mut tx = pool
                .begin()
                .await
                .context("failed to start a forward revision")?;
            let held = alias.hold_menus(&mut tx, id, true, sure).await?;
            // After the menus, as whoever deletes the account takes them.
            first
                .hold_account(&mut tx, author_id, alias.addresses_change())
                .await?;
            uploads.write(&mut tx).await?;
            // Only an item the request's site can see takes a revision.
            let Some(row) = Self::lock_row(&mut tx, id).await? else {
                anyhow::bail!("item not found: {id}");
            };
            if held || alias.unchanged(&mut tx, id).await?.is_some() {
                break (tx, row, held);
            }
            // The address went meanwhile: again, the menus first.
            tx.rollback()
                .await
                .context("failed to start a forward revision again")?;
            sure = true;
        };
        Self::unmoved(&mut tx, id, decided_on).await?;
        Self::still_at(expected, decided_on.and_then(|d| d.current), decided_on)?;
        let continued = if check.is_some() || title.is_none() || fields.is_none() {
            let row: (String, serde_json::Value, i16) = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT COALESCE(r.title, i.title), COALESCE(r.fields, i.fields), i.status FROM item i \
                 LEFT JOIN LATERAL (SELECT ir.title, ir.fields FROM ({newest}) w \
                 JOIN item_revision ir ON ir.id = w.rid ORDER BY w.at DESC, w.ord DESC LIMIT 1) r \
                 ON true WHERE i.id = $1",
                newest = NEWEST_LIVE_HISTORY.replace("{item}", "i.id"),
            )))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .context("failed to read the revision a forward revision continues")?;
            Some(row)
        } else {
            None
        };
        // A forward revision leaves the item's status as it is: the rules
        // judge it with the item's.
        if let (Some(check), Some((locked_title, locked_fields, locked_status))) =
            (check, &continued)
        {
            check
                .run(
                    &mut tx,
                    fields.as_ref(),
                    title,
                    None,
                    locked_fields,
                    locked_title,
                    *locked_status,
                )
                .await?;
        }
        let (title, fields) = match continued {
            Some((latest_title, latest_fields, _)) => (
                title.map_or(latest_title, str::to_string),
                fields.unwrap_or(latest_fields),
            ),
            None => (
                title.unwrap_or_default().to_string(),
                fields.unwrap_or_default(),
            ),
        };
        if addressed {
            crate::content::item_alias::write(
                &mut tx,
                crate::content::item_alias::Holder {
                    id,
                    language: &row.language,
                    row_stage: row.stage_id,
                    pending: None,
                    revision: row.current_revision_id.unwrap_or(id),
                    by: Some(author_id),
                },
                alias,
            )
            .await?;
        }
        let inserted = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, moderation_state, tenant_id, retention_days, alias) \
             SELECT $1, $2, $3, $4, 0, $5, $6, $7, $8, tenant_id, retention_days, item_alias_value($2, NULL) FROM item WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(revision_id)
        .bind(id)
        .bind(author_id)
        .bind(&title)
        .bind(&fields)
        .bind(chrono::Utc::now().timestamp())
        .bind(log)
        .bind(moderation_state)
        .execute(&mut *tx)
        .await
        .context("failed to insert a forward revision")?;
        if inserted.rows_affected() == 0 {
            anyhow::bail!("item not found: {id}");
        }
        tx.commit()
            .await
            .context("failed to commit a forward revision")?;
        Ok(revision_id)
    }

    /// Record a revision of item `id` made in `stage` and point the stage's
    /// pending revision of the item at it (B441), in one transaction. The
    /// pointer's base is the item's current revision when the stage first
    /// edits it, and stays as it was on every later edit. The item row is not
    /// touched. Returns the revision's id.
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_stage_revision(
        pool: &PgPool,
        id: Uuid,
        stage: Uuid,
        author_id: Uuid,
        title: &str,
        status: i16,
        fields: &serde_json::Value,
        log: Option<&str>,
        moderation_state: Option<&str>,
        base: Option<Uuid>,
    ) -> Result<Uuid> {
        Self::insert_stage_revision_checked(
            pool,
            id,
            stage,
            author_id,
            Some(title),
            status,
            Some(fields.clone()),
            log,
            moderation_state,
            base,
            None,
            None,
            None,
            &crate::content::item_alias::AliasWrite::Keep,
            &NewMedia::default(),
        )
        .await
        .map(|(revision_id, _, _)| revision_id)
    }

    /// [`Self::insert_stage_revision`] built over the version it continues as
    /// read under the item's row lock: the stage's pending revision, or the
    /// item as it is when the stage has none. `title` and `fields` the write
    /// leaves `None` are that version's; with `check`, the write is judged
    /// again over its title and fields, and nothing is written on a refusal.
    /// The revision's unique values are claimed for the stage
    /// ([`crate::content::item_write::apply_row_effects`]) in the same
    /// transaction, after `adoption` gives the files its `File` values attach
    /// a media item each ([`crate::content::media::adopt_files`]).
    /// `uploads` are the media items made with the save, written before it.
    /// Returns the revision's id, title and fields.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn insert_stage_revision_checked(
        pool: &PgPool,
        id: Uuid,
        stage: Uuid,
        author_id: Uuid,
        title: Option<&str>,
        status: i16,
        fields: Option<serde_json::Value>,
        log: Option<&str>,
        moderation_state: Option<&str>,
        base: Option<Uuid>,
        decided_on: Option<&DecidedOn>,
        check: Option<&crate::content::item_checks::LockedCheck>,
        adoption: Option<(
            crate::content::media::Adoption<'_>,
            &crate::content::file_refs::FileReferences,
        )>,
        alias: &crate::content::item_alias::AliasWrite,
        uploads: &NewMedia<'_>,
    ) -> Result<(Uuid, String, serde_json::Value)> {
        let revision_id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let mut tx = pool.begin().await.context("failed to start a stage save")?;
        uploads.write(&mut tx).await?;
        // The revision takes its item's site; another site's item takes none.
        if !Self::lock_item_row(&mut tx, id).await? {
            anyhow::bail!("item not found: {id}");
        }
        Self::unmoved(&mut tx, id, decided_on).await?;
        // Always read: the version continued is also what the stage held
        // before, whose unique claims the save may release.
        let (item_type, pending_title, previous, pending_status, language, row_stage): (
            String,
            String,
            serde_json::Value,
            i16,
            String,
            Uuid,
        ) = sqlx::query_as(
            "SELECT i.type, COALESCE(r.title, i.title), COALESCE(r.fields, i.fields), \
                 COALESCE(r.status, i.status), i.language, i.stage_id \
                 FROM item i \
                 LEFT JOIN stage_item_revision p ON p.item_id = i.id AND p.stage_id = $2 \
                 LEFT JOIN item_revision r ON r.id = p.revision_id \
                 WHERE i.id = $1",
        )
        .bind(id)
        .bind(stage)
        .fetch_one(&mut *tx)
        .await
        .context("failed to read the version a stage save continues")?;
        if let Some(check) = check {
            check
                .run(
                    &mut tx,
                    fields.as_ref(),
                    title,
                    Some(status),
                    &previous,
                    &pending_title,
                    pending_status,
                )
                .await?;
        }
        let title = title.map_or(pending_title, str::to_string);
        // What the stage held, kept apart only when the save replaces it.
        let (fields, replaced) = match fields {
            Some(fields) => (fields, Some(previous)),
            None => (previous, None),
        };
        // The stage's address of the item, which its revision records.
        let recorded = crate::content::item_alias::write(
            &mut tx,
            crate::content::item_alias::Holder {
                id,
                language: &language,
                row_stage,
                pending: Some(stage),
                revision: revision_id,
                by: Some(author_id),
            },
            alias,
        )
        .await?;
        let inserted = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
             log, moderation_state, tenant_id, stage_id, retention_days, alias) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, tenant_id, $10, retention_days, \
                    COALESCE($11, item_alias_value($2, $10)) FROM item WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(revision_id)
        .bind(id)
        .bind(author_id)
        .bind(&title)
        .bind(status)
        .bind(&fields)
        .bind(now)
        .bind(log)
        .bind(moderation_state)
        .bind(stage)
        .bind(recorded)
        .execute(&mut *tx)
        .await
        .context("failed to insert the stage's revision")?;
        if inserted.rows_affected() == 0 {
            anyhow::bail!("item not found: {id}");
        }
        Self::point_stage_at(&mut tx, stage, id, revision_id, base, author_id, now).await?;
        let row = crate::content::item_write::ItemRow {
            id,
            item_type: &item_type,
            fields: &fields,
            menu: None,
        };
        if let Some((adoption, refs)) = adoption {
            adoption.run(&mut tx, row, refs).await?;
        }
        crate::content::item_write::apply_row_effects(
            &mut tx,
            Some(crate::content::item_write::ItemRow {
                id,
                item_type: &item_type,
                fields: replaced.as_ref().unwrap_or(&fields),
                menu: None,
            }),
            Some(row),
            crate::content::item_write::WriteStage::Pending(stage),
        )
        .await?;
        tx.commit().await.context("failed to commit a stage save")?;
        Ok((revision_id, title, fields))
    }

    /// Point `stage` at `revision` of item `id`. The stage's first edit of the
    /// item records `base`, the current revision the edit was built from (as
    /// the caller read it, so a Live save landing after that read is still a
    /// `live_modified` conflict), with who and when; a later edit moves only
    /// the revision. Every stage write of an item (a save, an import) uses it.
    ///
    /// The pointer is written only for a revision of that item made in that
    /// stage: readers put the revision over the item it points from, so a
    /// mismatched pair is refused here rather than shown as another item's
    /// content.
    pub async fn point_stage_at(
        conn: &mut sqlx::PgConnection,
        stage: Uuid,
        id: Uuid,
        revision: Uuid,
        base: Option<Uuid>,
        staged_by: Uuid,
        staged_at: i64,
    ) -> Result<()> {
        let written = sqlx::query(
            "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, \
             staged_by, staged_at) \
             SELECT $1, $2, r.id, $4, $5, $6 FROM item_revision r \
             WHERE r.id = $3 AND r.item_id = $2 AND r.stage_id = $1 \
             ON CONFLICT (stage_id, item_id) DO UPDATE SET revision_id = EXCLUDED.revision_id",
        )
        .bind(stage)
        .bind(id)
        .bind(revision)
        .bind(base)
        .bind(staged_by)
        .bind(staged_at)
        .execute(conn)
        .await
        .context("failed to point the stage at its revision")?;
        if written.rows_affected() == 0 {
            anyhow::bail!(
                "revision {revision} is not a revision of item {id} made in stage {stage}; \
                 the stage was not pointed at it"
            );
        }
        Ok(())
    }

    /// The revision of item `id` pending in `stage`, if the stage has one.
    pub async fn pending_revision(
        pool: &PgPool,
        stage: Uuid,
        id: Uuid,
    ) -> Result<Option<ItemRevision>> {
        sqlx::query_as::<_, ItemRevision>(
            "SELECT r.id, r.item_id, r.author_id, r.title, r.status, r.fields, r.created, r.log, \
             r.change_summary, r.ai_generated, r.moderation_state FROM stage_item_revision p \
             JOIN item_revision r ON r.id = p.revision_id \
             WHERE p.stage_id = $1 AND p.item_id = $2",
        )
        .bind(stage)
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to read the stage's pending revision")
    }

    /// The items of moderated types whose latest revision is not published,
    /// newest change first: the moderated content list, for a caller that only
    /// ever deals with the shipped editorial workflow's `published` state.
    /// `state` narrows it to one state. A revision saved before its type was
    /// moderated reads its state from its status, as
    /// `content::moderation::ModerationWorkflow::state_of` does.
    ///
    /// A thin wrapper over [`Self::list_moderated_for_workflows`], which a
    /// caller juggling more than one workflow's published states needs.
    pub async fn list_moderated(
        pool: &PgPool,
        state: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ModeratedItem>> {
        let only = state.map(|s| vec![s.to_string()]);
        Self::list_moderated_for_workflows(
            pool,
            &[],
            &["published".to_string()],
            only.as_deref(),
            None,
            limit,
        )
        .await
    }

    /// [`Self::list_moderated`], excluding every state in `published_states`
    /// rather than the literal `published`, and narrowed to `only` when given
    /// (a single-state filter, or the dashboard's set of states a reviewer
    /// should see): what a site with more than one moderation workflow in use
    /// needs, since a workflow may name its published state something other
    /// than `published`.
    pub async fn list_moderated_for_workflows(
        pool: &PgPool,
        types: &[(String, crate::content::moderation::ModerationWorkflow)],
        published_states: &[String],
        only: Option<&[String]>,
        workflow: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ModeratedItem>> {
        let resolved = resolved_states(types);
        sqlx::query_as::<_, ModeratedItem>(AssertSqlSafe(format!(
            "SELECT id, item_type, title, author_id, changed, state, workflow, ahead FROM ( \
                 SELECT i.id, i.type AS item_type, r.title, r.author_id, r.created AS changed, \
                        CASE WHEN m.type IS NULL THEN COALESCE(r.moderation_state, \
                                 CASE WHEN r.status = 1 THEN 'published' ELSE 'draft' END) \
                             WHEN r.moderation_state = ANY(m.known) THEN r.moderation_state \
                             WHEN r.status = 1 THEN m.pub ELSE m.def END AS state, \
                        m.wf AS workflow, \
                        (r.id IS DISTINCT FROM i.current_revision_id) AS ahead \
                 FROM item i \
                 JOIN LATERAL item_type_of(i.tenant_id, i.type) t \
                      ON t.settings -> 'moderation' = 'true'::jsonb{tenant} AND {kind} \
                 JOIN LATERAL ( \
                     SELECT ir.id, ir.title, ir.author_id, ir.created, ir.status, ir.moderation_state \
                     FROM ({newest}) w JOIN item_revision ir ON ir.id = w.rid \
                     ORDER BY w.at DESC, w.ord DESC LIMIT 1 \
                 ) r ON true \
                 LEFT JOIN jsonb_to_recordset($4::jsonb) \
                     AS m(type text, wf text, known text[], pub text, def text) ON m.type = i.type \
             ) latest \
             WHERE NOT (state = ANY($1)) AND ($2::text[] IS NULL OR state = ANY($2)) \
             AND ($5::text IS NULL OR workflow = $5) \
             ORDER BY changed DESC, id DESC LIMIT $3",
            newest = NEWEST_LIVE_HISTORY.replace("{item}", "i.id"),
            kind = crate::content::kind::listable_predicate_on("i"),
            tenant = crate::tenant_scope::sql_filter("i.tenant_id")
        )))
        .bind(published_states)
        .bind(only)
        .bind(limit)
        .bind(resolved)
        .bind(workflow)
        .fetch_all(pool)
        .await
        .context("failed to list moderated items")
    }

    /// The translations of items of moderated types whose latest version is not
    /// published, newest change first: [`Self::list_moderated_for_workflows`] for
    /// the words of one language. Only the moderated content list asks: every
    /// other listing and count leaves translations out, the dashboard's too.
    ///
    /// Words that were taken off the site before the type was moderated wait for
    /// nobody, and are not here.
    pub async fn list_moderated_translations(
        pool: &PgPool,
        types: &[(String, crate::content::moderation::ModerationWorkflow)],
        published_states: &[String],
        only: Option<&[String]>,
        workflow: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ModeratedTranslation>> {
        sqlx::query_as::<_, ModeratedTranslation>(AssertSqlSafe(format!(
            "SELECT item_id, language, version, item_type, title, author_id, changed, state, ahead \
             FROM ( \
                 SELECT o.id AS item_id, i.language::text AS language, r.id AS version, \
                        o.type AS item_type, r.title, r.author_id, r.created AS changed, \
                        CASE WHEN r.moderation_state = ANY(m.known) THEN r.moderation_state \
                             WHEN r.status = 1 THEN m.pub ELSE m.def END AS state, \
                        m.wf AS workflow, \
                        (i.status = 1 AND r.id IS DISTINCT FROM i.current_revision_id) AS ahead \
                 FROM item i \
                 JOIN item o ON o.id = i.host_id \
                 JOIN jsonb_to_recordset($4::jsonb) \
                     AS m(type text, wf text, known text[], pub text, def text) ON m.type = o.type \
                 JOIN item_revision r ON r.id = {latest} \
                 WHERE i.kind = 8{tenant} AND (r.status = 1 OR r.moderation_state IS NOT NULL) \
             ) latest \
             WHERE NOT (state = ANY($1)) AND ($2::text[] IS NULL OR state = ANY($2)) \
             AND ($5::text IS NULL OR workflow = $5) \
             ORDER BY changed DESC, version DESC LIMIT $3",
            latest = latest_version_sql("i.id"),
            tenant = crate::tenant_scope::sql_filter("i.tenant_id")
        )))
        .bind(published_states)
        .bind(only)
        .bind(limit)
        .bind(resolved_states(types))
        .bind(workflow)
        .fetch_all(pool)
        .await
        .context("failed to list moderated translations")
    }

    /// A revision in its item's Live history; a stage's own revision is
    /// `None` here, as it is absent from the list.
    pub async fn get_revision(pool: &PgPool, revision_id: Uuid) -> Result<Option<ItemRevision>> {
        // Another site's revision does not exist in this request's site.
        let revision = sqlx::query_as::<_, ItemRevision>(AssertSqlSafe(format!(
            "SELECT id, item_id, author_id, title, status, fields, created, log, \
             change_summary, ai_generated, moderation_state FROM item_revision WHERE id = $1 \
             AND {}{}",
            LIVE_HISTORY,
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(revision_id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch revision")?;

        Ok(revision)
    }

    /// The revisions of `item_id` among `revision_ids`, newest first.
    ///
    /// Scoped to the item in the query itself, so an id belonging to another
    /// item is simply not returned: a caller compares the result with what it
    /// asked for and treats a missing id as not found.
    pub async fn get_revisions_by_ids(
        pool: &PgPool,
        item_id: Uuid,
        revision_ids: &[Uuid],
    ) -> Result<Vec<ItemRevision>> {
        let revisions = sqlx::query_as::<_, ItemRevision>(AssertSqlSafe(format!(
            "SELECT id, item_id, author_id, title, status, fields, created, log, \
             change_summary, ai_generated, moderation_state FROM item_revision \
             WHERE item_id = $1 AND id = ANY($2) AND {live}{tenant} ORDER BY created DESC, id DESC",
            live = LIVE_HISTORY,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_id)
        .bind(revision_ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch revisions by id")?;

        Ok(revisions)
    }

    /// Revert an item to a previous revision.
    /// Creates a new revision with the old revision's content.
    pub async fn revert_to_revision(
        pool: &PgPool,
        item_id: Uuid,
        revision_id: Uuid,
        author_id: Uuid,
    ) -> Result<Self> {
        // Fetch the target revision
        let revision = Self::get_revision(pool, revision_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("revision not found"))?;

        if revision.item_id != item_id {
            anyhow::bail!("revision does not belong to this item");
        }

        // Create update input from revision
        let input = UpdateItem {
            author_id: None,
            created: None,
            stage_id: None,
            title: Some(revision.title),
            status: Some(revision.status),
            promote: None,
            sticky: None,
            fields: Some(revision.fields),
            log: Some(format!("Reverted to revision {revision_id}")),
        };

        // Update creates a new revision with the old content
        Self::update(pool, item_id, author_id, input)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to revert item"))
    }

    /// Count the content of a type.
    pub async fn count_by_type(pool: &PgPool, item_type: &str) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM item WHERE type = $1 AND {kind}{tenant}",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_type)
        .fetch_one(pool)
        .await
        .context("failed to count items")?;

        Ok(count)
    }

    /// List all items with pagination.
    pub async fn list_all(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Self>> {
        let items = sqlx::query_as::<_, Item>(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE 1=1 AND {kind}{tenant} ORDER BY changed DESC LIMIT $1 OFFSET $2",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list all items")?;

        Ok(items)
    }

    /// One keyset page of items, by id ascending: those after `after` (the
    /// last id of the page before; `None` starts at the first), at most
    /// `limit`, of `item_type` and `status` when given, on every stage.
    ///
    /// Read in the current scope as every other list here is, so inside a
    /// site's scope it lists that site's items alone. The cursor excludes
    /// any later insert with an id at or below it.
    pub(crate) async fn keyset_page(
        pool: &PgPool,
        item_type: Option<&str>,
        status: Option<i16>,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<ItemSummary>> {
        let (conditions, n) =
            filter_conditions(item_type.is_some(), status.is_some(), false, false, None);
        let sql = format!(
            "SELECT id, type, status, title, changed FROM item WHERE (${n}::uuid IS NULL OR id > ${n}){conditions} ORDER BY id LIMIT ${}",
            n + 1
        );
        let mut query = sqlx::query_as::<_, ItemSummary>(AssertSqlSafe(sql));
        if let Some(t) = item_type {
            query = query.bind(t);
        }
        if let Some(s) = status {
            query = query.bind(s);
        }
        query
            .bind(after)
            .bind(limit)
            .fetch_all(pool)
            .await
            .context("failed to list a page of items")
    }

    /// List items with optional filters, on every stage.
    ///
    /// Newest change first, ties broken by id so a page is stable.
    ///
    /// `group` is a group predicate over the `item` row (B298b) the list is
    /// also restricted by; `None` leaves the statement as it was.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_filtered(
        pool: &PgPool,
        item_type: Option<&str>,
        status: Option<i16>,
        author_id: Option<Uuid>,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        Self::list_where(
            pool, item_type, status, author_id, None, group, limit, offset,
        )
        .await
    }

    /// List items with optional filters, on `stage_ids` only: what a read made
    /// for a request may list (`item-api` `query-items`).
    pub async fn list_filtered_on_stages(
        pool: &PgPool,
        item_type: Option<&str>,
        status: Option<i16>,
        stage_ids: &[Uuid],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        Self::list_where(
            pool,
            item_type,
            status,
            None,
            Some(stage_ids),
            None,
            limit,
            offset,
        )
        .await
    }

    /// The statement [`Self::list_where`] runs, for which filters are set.
    fn list_where_sql(
        item_type: bool,
        status: bool,
        author_id: bool,
        stage_ids: bool,
        group: Option<&str>,
    ) -> String {
        let mut query = String::from(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE 1=1",
        );
        let (conditions, param_idx) =
            filter_conditions(item_type, status, author_id, stage_ids, group);
        query.push_str(&conditions);
        query.push_str(&format!(
            " ORDER BY changed DESC, id DESC LIMIT ${} OFFSET ${}",
            param_idx,
            param_idx + 1
        ));
        query
    }

    #[allow(clippy::too_many_arguments)]
    async fn list_where(
        pool: &PgPool,
        item_type: Option<&str>,
        status: Option<i16>,
        author_id: Option<Uuid>,
        stage_ids: Option<&[Uuid]>,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        let group = group.map(crate::group::GroupPredicate::to_sql);
        let query = Self::list_where_sql(
            item_type.is_some(),
            status.is_some(),
            author_id.is_some(),
            stage_ids.is_some(),
            group.as_deref(),
        );

        let mut query_builder = sqlx::query_as::<_, Item>(AssertSqlSafe(query));

        if let Some(t) = item_type {
            query_builder = query_builder.bind(t);
        }
        if let Some(s) = status {
            query_builder = query_builder.bind(s);
        }
        if let Some(a) = author_id {
            query_builder = query_builder.bind(a);
        }
        if let Some(stages) = stage_ids {
            query_builder = query_builder.bind(stages.to_vec());
        }

        query_builder = query_builder.bind(limit).bind(offset);

        let items = query_builder
            .fetch_all(pool)
            .await
            .context("failed to list filtered items")?;

        Ok(items)
    }

    /// Count items with optional filters.
    /// `group` restricts the count as it restricts [`Self::list_filtered`].
    pub async fn count_filtered(
        pool: &PgPool,
        item_type: Option<&str>,
        status: Option<i16>,
        author_id: Option<Uuid>,
        group: Option<&crate::group::GroupPredicate>,
    ) -> Result<i64> {
        let group = group.map(crate::group::GroupPredicate::to_sql);
        let query = Self::count_filtered_sql(
            item_type.is_some(),
            status.is_some(),
            author_id.is_some(),
            group.as_deref(),
        );

        let mut query_builder = sqlx::query_scalar::<_, i64>(AssertSqlSafe(query));

        if let Some(t) = item_type {
            query_builder = query_builder.bind(t);
        }
        if let Some(s) = status {
            query_builder = query_builder.bind(s);
        }
        if let Some(a) = author_id {
            query_builder = query_builder.bind(a);
        }

        let count = query_builder
            .fetch_one(pool)
            .await
            .context("failed to count filtered items")?;

        Ok(count)
    }

    /// The statement [`Self::count_filtered`] runs, for which filters are set.
    fn count_filtered_sql(
        item_type: bool,
        status: bool,
        author_id: bool,
        group: Option<&str>,
    ) -> String {
        let mut query = String::from("SELECT COUNT(*) FROM item WHERE 1=1");
        query.push_str(&filter_conditions(item_type, status, author_id, false, group).0);
        query
    }

    /// The items of `item_type`, newest first, restricted by `group` when
    /// there is one: the REST list of one type, whose caller narrows the
    /// statuses. Without a group predicate it runs the statement of
    /// [`Self::list_by_type`].
    pub async fn list_of_type(
        pool: &PgPool,
        item_type: &str,
        group: Option<&crate::group::GroupPredicate>,
    ) -> Result<Vec<Self>> {
        let group = group.map(crate::group::GroupPredicate::to_sql);
        sqlx::query_as::<_, Item>(AssertSqlSafe(Self::list_of_type_sql(group.as_deref())))
            .bind(item_type)
            .fetch_all(pool)
            .await
            .context("failed to list items by type")
    }

    /// The statement [`Self::list_of_type`] runs.
    fn list_of_type_sql(group: Option<&str>) -> String {
        // The site first, then the group predicate.
        let group = crate::tenant_scope::sql_filter("tenant_id")
            + &group.map(|g| format!(" AND {g}")).unwrap_or_default();
        format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE type = $1 AND {kind}{group} ORDER BY created DESC",
            kind = crate::content::kind::listable_predicate()
        )
    }

    /// One page of the admin content listing, and how many items match.
    ///
    /// The filters are optional: the type, the status, `title_like`, an
    /// `ILIKE` pattern (see `routes::admin_list::ListQuery::like`), and a
    /// language. With `translations` (`trovato_content_translation` is on) the
    /// title and the language match an item's translations too.
    /// `changed_in` keeps the items a stage changes (B431): those created on
    /// it, those it holds a pending revision of, and those it records a
    /// deletion of.
    /// `order_by` must come from the listing's own allowed columns, never from
    /// the request; ties fall back to the newest change, then the id.
    #[allow(clippy::too_many_arguments)]
    pub async fn admin_page(
        pool: &PgPool,
        item_type: Option<&str>,
        status: Option<i16>,
        title_like: Option<&str>,
        language: Option<&str>,
        translations: bool,
        changed_in: Option<Uuid>,
        order_by: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Self>, i64)> {
        let mut conditions = String::new();
        let mut n = 0;
        if item_type.is_some() {
            n += 1;
            conditions.push_str(&format!(" AND type = ${n}"));
        }
        if status.is_some() {
            n += 1;
            conditions.push_str(&format!(" AND status = ${n}"));
        }
        if title_like.is_some() {
            n += 1;
            if translations {
                conditions.push_str(&format!(
                    " AND (title ILIKE ${n} OR EXISTS (SELECT 1 FROM item t \
                     WHERE t.host_id = item.id AND t.kind = 8 AND t.status = 1 \
                       AND t.title ILIKE ${n}))"
                ));
            } else {
                conditions.push_str(&format!(" AND title ILIKE ${n}"));
            }
        }
        if language.is_some() {
            n += 1;
            if translations {
                conditions.push_str(&format!(
                    " AND (language = ${n} OR EXISTS (SELECT 1 FROM item t \
                     WHERE t.host_id = item.id AND t.kind = 8 AND t.status = 1 \
                       AND t.language = ${n}))"
                ));
            } else {
                conditions.push_str(&format!(" AND language = ${n}"));
            }
        }
        if changed_in.is_some() {
            n += 1;
            conditions.push_str(&format!(
                " AND (stage_id = ${n} \
                 OR EXISTS (SELECT 1 FROM stage_item_revision p \
                     WHERE p.item_id = item.id AND p.stage_id = ${n}) \
                 OR EXISTS (SELECT 1 FROM stage_deletion d WHERE d.entity_type = 'item' \
                     AND d.entity_id = item.id::text AND d.stage_id = ${n}))"
            ));
        }
        // Ties fall back to the newest first, then the id, so a page is
        // stable; a sort by `changed` needs only the id after it.
        let ties = if order_by.starts_with("changed ") {
            "id DESC"
        } else {
            "changed DESC, id DESC"
        };
        conditions.push_str(&format!(
            " AND {}",
            crate::content::kind::listable_predicate()
        ));
        conditions.push_str(&crate::tenant_scope::sql_filter("tenant_id"));
        let list_sql = format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
             FROM item WHERE 1=1{conditions} ORDER BY {order_by}, {ties} \
             LIMIT ${} OFFSET ${}",
            n + 1,
            n + 2
        );
        let count_sql = format!("SELECT COUNT(*) FROM item WHERE 1=1{conditions}");

        let mut list = sqlx::query_as::<_, Item>(AssertSqlSafe(list_sql));
        let mut count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(count_sql));
        if let Some(t) = item_type {
            list = list.bind(t);
            count = count.bind(t);
        }
        if let Some(s) = status {
            list = list.bind(s);
            count = count.bind(s);
        }
        if let Some(l) = title_like {
            list = list.bind(l);
            count = count.bind(l);
        }
        if let Some(code) = language {
            list = list.bind(code);
            count = count.bind(code);
        }
        if let Some(stage) = changed_in {
            list = list.bind(stage);
            count = count.bind(stage);
        }
        let items = list
            .bind(limit)
            .bind(offset)
            .fetch_all(pool)
            .await
            .context("failed to list the admin content page")?;
        let total = count
            .fetch_one(pool)
            .await
            .context("failed to count the admin content page")?;
        Ok((items, total))
    }

    /// Count all content items: the rows [`Self::list_all`] lists.
    pub async fn count_all(pool: &PgPool) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM item WHERE {kind}{tenant}",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .fetch_one(pool)
        .await
        .context("failed to count all items")?;

        Ok(count)
    }

    /// Find items that reference `target_id` in the `field_name` RecordReference
    /// field, via GIN-indexed JSONB containment (P11g / D-57).
    ///
    /// Replaces the former `LIMIT 50`-per-type reverse scan (`routes/item.rs`)
    /// that silently dropped referrers past the fiftieth. This is
    /// **superset-correct**: it returns *every* referencing item, matching whether
    /// the reference is stored as a bare UUID string (`"<uuid>"`, single-value
    /// RecordReference) or as an element of a JSON array (`["<uuid>", …]`,
    /// multi-value). Both `@>` containment forms are served by the existing
    /// `idx_item_fields` GIN index on `item(fields)`.
    ///
    /// `item_type` optionally scopes to one content type (the item-view page
    /// resolves references per declaring type). `field_name` is a validated
    /// content-type field name and `target_id` is bound as a JSONB **parameter**,
    /// so there is no interpolation surface.
    pub async fn find_referencing(
        pool: &PgPool,
        item_type: Option<&str>,
        field_name: &str,
        target_id: Uuid,
    ) -> Result<Vec<Self>> {
        let id_str = target_id.to_string();
        // The two storage shapes a RecordReference value can take.
        let scalar = serde_json::json!({ field_name: id_str });
        let array = serde_json::json!({ field_name: [id_str] });

        let mut sql = String::from(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
             FROM item WHERE (fields @> $1::jsonb OR fields @> $2::jsonb)",
        );
        sql.push_str(" AND ");
        sql.push_str(crate::content::kind::listable_predicate());
        if item_type.is_some() {
            sql.push_str(" AND type = $3");
        }
        sql.push_str(&crate::tenant_scope::sql_filter("tenant_id"));
        sql.push_str(" ORDER BY changed DESC");

        let mut query = sqlx::query_as::<_, Item>(AssertSqlSafe(sql))
            .bind(scalar)
            .bind(array);
        if let Some(t) = item_type {
            query = query.bind(t);
        }

        query
            .fetch_all(pool)
            .await
            .context("failed to find referencing items")
    }

    /// Count published content items (live stage only): the rows
    /// [`Self::list_published`] lists.
    pub async fn count_published(pool: &PgPool) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM item WHERE status = 1 AND stage_id = $1 AND {kind}{tenant}",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(LIVE_STAGE_ID)
        .fetch_one(pool)
        .await
        .context("failed to count published items")?;

        Ok(count)
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Without a group predicate the filtered list and count are the
    /// statements they were before groups (B298b).
    #[test]
    fn without_group_rules_the_filtered_list_sql_is_unchanged() {
        assert_eq!(
            Item::list_where_sql(true, true, false, false, None),
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE 1=1 AND type = $1 AND status = $2 AND kind = 0 ORDER BY changed DESC, id DESC LIMIT $3 OFFSET $4"
        );
        assert_eq!(
            Item::list_where_sql(true, true, true, true, None),
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE 1=1 AND type = $1 AND status = $2 AND author_id = $3 AND stage_id = ANY($4) AND kind = 0 ORDER BY changed DESC, id DESC LIMIT $5 OFFSET $6"
        );
        assert_eq!(
            Item::count_filtered_sql(true, true, true, None),
            "SELECT COUNT(*) FROM item WHERE 1=1 AND type = $1 AND status = $2 AND author_id = $3 AND kind = 0"
        );
        assert_eq!(
            Item::count_filtered_sql(false, false, false, None),
            "SELECT COUNT(*) FROM item WHERE 1=1 AND kind = 0"
        );
        // A group predicate is one more condition, binding nothing.
        assert_eq!(
            Item::list_of_type_sql(None),
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE type = $1 AND kind = 0 ORDER BY created DESC"
        );
        assert_eq!(
            Item::count_filtered_sql(true, false, false, Some("(G)")),
            "SELECT COUNT(*) FROM item WHERE 1=1 AND type = $1 AND kind = 0 AND (G)"
        );
        assert_eq!(
            Item::list_where_sql(false, true, false, false, Some("(G)")),
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind FROM item WHERE 1=1 AND status = $1 AND kind = 0 AND (G) ORDER BY changed DESC, id DESC LIMIT $2 OFFSET $3"
        );
    }

    #[test]
    fn item_status_checks() {
        let item = Item {
            id: Uuid::now_v7(),
            current_revision_id: Some(Uuid::now_v7()),
            item_type: "page".to_string(),
            title: "Test".to_string(),
            author_id: Uuid::nil(),
            status: 1,
            created: 0,
            changed: 0,
            promote: 1,
            sticky: 0,
            fields: serde_json::json!({}),
            stage_id: LIVE_STAGE_ID,
            language: "en".to_string(),
            item_group_id: Uuid::now_v7(),
            retention_days: None,
            comment_mode: None,
            kind: 0,
        };

        assert!(item.is_published());
        assert!(item.is_promoted());
        assert!(!item.is_sticky());
    }

    #[test]
    fn create_item_input() {
        let input = CreateItem {
            item_type: "blog".to_string(),
            title: "Test Post".to_string(),
            author_id: Uuid::nil(),
            status: Some(1),
            promote: None,
            sticky: None,
            fields: Some(serde_json::json!({"body": {"value": "Hello"}})),
            stage_id: None,
            language: None,
            log: None,
        };

        assert_eq!(input.item_type, "blog");
        assert_eq!(input.title, "Test Post");
    }
}
