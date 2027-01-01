//! Tags as items (BG11 part 12): what [`ItemService`] does with an item of
//! kind `tag`.
//!
//! A tag item is in a category (`item.category_id`), which stays config, with
//! its `hierarchy` and its owner. Its title is the label; the `tag` type
//! gives it a `description`, a `weight`, a `slug` and its `parent` field, the
//! tags of the same category it is under. The site still reads and writes
//! the tags of `category_tag`; the move of what is stored there is the next
//! part of the work.
//!
//! ## Parents
//!
//! `item_tag_parent` holds one row per tag and parent, written from the
//! `parent` field by every write of a tag row, in its transaction
//! (`row_effects`, from [`crate::content::item_write::apply_row_effects`]),
//! so an import and a config import of items follow the same rules as
//! [`ItemService::create_tag`]:
//!
//! - a parent is a tag item of the same category on the same site
//!   ([`PARENT_NOT_FOUND`] otherwise);
//! - a flat category (`hierarchy` 0) takes no parent ([`FLAT`]), one of
//!   `hierarchy` 1 takes at most one ([`ONE_PARENT`]), one of `hierarchy` 2
//!   any number;
//! - no change makes a tag its own ancestor ([`CYCLE`]).
//!
//! A write that changes a tag's parents first locks its category's row
//! (`FOR NO KEY UPDATE`), and only then reads the tree, so two changes that would
//! make a cycle together are made one after the other, and the second is
//! refused. [`ItemService`]'s tag writes take that lock as their
//! transaction's first statement, before the tag's own row, so two of them
//! never wait on each other's rows.
//!
//! ## Slugs
//!
//! A slug is unique in its category on its site, by the partial unique index
//! `idx_item_tag_slug`; a write the index refuses is a `unique` refusal of
//! the `slug` field. A tag made without a slug gets one from its label, the
//! first of `label`, `label-1`, ... that no tag of its category has, as a
//! tag of `category_tag` does.
//!
//! ## Taps
//!
//! Plugins hear of a tag item as they hear of a tag of `category_tag`:
//! through `tap_categories_term_insert`, `_update` and `_delete`, after the
//! commit, with the same `TermEventData` ([`crate::gather::term_taps`]), and
//! through no item tap. Deleting a tag announces each child it leaves as
//! changed.
//!
//! ## Reads
//!
//! By slug ([`by_slug_sql`]), the category's tags in order by cursor
//! ([`in_order_sql`]), by the start of the label ([`by_prefix_sql`]), and the
//! children ([`children_sql`]) and descendants ([`descendants_sql`]) through
//! `item_tag_parent`: each one index range, with no `OFFSET` and no count.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use super::field_values::{FieldValueError, InvalidFieldValues};
use super::item_checks::{LinkTargets, Titles};
use super::item_service::ItemService;
use super::item_write::ItemRow;
use super::kind::{TAG_CODE, TAG_KIND};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::models::{Category, CategoryRefused, CreateItem, Item, UpdateItem};
use crate::tap::UserContext;

/// The type of a tag item that the kernel seeds, and every category's
/// `tag_type` unless a site names another.
pub const TAG_TYPE: &str = "tag";

/// The field holding the tag's description.
pub const DESCRIPTION: &str = "description";
/// The field holding the tag's weight.
pub const WEIGHT: &str = "weight";
/// The field holding the tag's slug.
pub const SLUG: &str = "slug";
/// The field naming the tag's parents.
pub const PARENT: &str = "parent";

/// A tag's own fields, which every tag type has and the tag's values hold:
/// any other field of its type is one a site added.
pub const OWN_FIELDS: [&str; 4] = [DESCRIPTION, WEIGHT, SLUG, PARENT];

/// The fields of `fields` beyond a tag's own ([`OWN_FIELDS`]): the ones a
/// site's tag type added, as stored.
pub fn extra_fields(fields: &Value) -> serde_json::Map<String, Value> {
    fields
        .as_object()
        .map(|map| {
            map.iter()
                .filter(|(name, _)| !OWN_FIELDS.contains(&name.as_str()))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Write `extra` into `fields`: each field it names beyond a tag's own set
/// to its value, or removed where the value is null; every other field as it
/// is. A tag's own field in `extra` is left out.
fn put_extra_fields(fields: &mut Value, extra: &serde_json::Map<String, Value>) {
    if let Some(map) = fields.as_object_mut() {
        for (name, value) in extra {
            if OWN_FIELDS.contains(&name.as_str()) {
                continue;
            }
            if value.is_null() {
                map.remove(name);
            } else {
                map.insert(name.clone(), value.clone());
            }
        }
    }
}

/// The unique index that keeps a slug to one tag of a category on a site.
pub const SLUG_INDEX: &str = "idx_item_tag_slug";

/// A parent that is not a tag of the same category on the same site.
pub const PARENT_NOT_FOUND: &str = "parent_not_found";
/// A parent in a flat category.
pub const FLAT: &str = "flat";
/// A second parent in a category that takes one.
pub const ONE_PARENT: &str = "one_parent";
/// A parent that would make the tag its own ancestor.
pub const CYCLE: &str = "cycle";

/// The category whose tags are the workflow stages: they stay rows of
/// `category_tag`, and no tag item is made in it.
const STAGES_CATEGORY: &str = "stages";

/// The most tags one ordered or autocomplete read returns.
pub const MAX_LIMIT: usize = 500;

/// How many times an edit is decided again when another edit of the tag came
/// between its read and its write.
const EDIT_ATTEMPTS: usize = 3;

/// The longest slug, as `category_tag.slug` holds.
const SLUG_MAX: usize = 120;

// ---------------------------------------------------------------------------
// What is written and read
// ---------------------------------------------------------------------------

/// A tag to make.
#[derive(Debug, Clone, Default)]
pub struct NewTag {
    /// Its category.
    pub category_id: String,
    /// Its label, the item's title.
    pub label: String,
    /// Its description.
    pub description: Option<String>,
    /// Its slug; one from the label when `None` or empty.
    pub slug: Option<String>,
    /// Its weight, 0 when `None`.
    pub weight: Option<i16>,
    /// Its parents, tags of the same category.
    pub parent_ids: Vec<Uuid>,
    /// The key of the owner route the writer came by, for a category a
    /// plugin owns: what `tap_vocabulary_owner_access` resolves to the
    /// category's owner, as on that route. `None` asks with the stored owner id.
    pub owner_key: Option<String>,
    /// The values of the fields its tag type has beyond a tag's own
    /// ([`OWN_FIELDS`]), by field name, as an item stores them. A tag's own
    /// field named here is left out: the members above hold those.
    pub fields: serde_json::Map<String, Value>,
}

/// An edit of a tag: what is `None` stays as it is, as for a tag of
/// `category_tag`. An empty slug clears it.
#[derive(Debug, Clone, Default)]
pub struct TagChange {
    /// The label.
    pub label: Option<String>,
    /// The description.
    pub description: Option<String>,
    /// The slug; `Some("")` clears it.
    pub slug: Option<String>,
    /// The weight.
    pub weight: Option<i16>,
    /// The parents, all of them.
    pub parent_ids: Option<Vec<Uuid>>,
    /// The owner route's key, as [`NewTag::owner_key`].
    pub owner_key: Option<String>,
    /// The fields of its tag type beyond a tag's own ([`OWN_FIELDS`]) that
    /// change: each one named is set, or removed where its value is null;
    /// one not named stays as stored. `None` changes none.
    pub fields: Option<serde_json::Map<String, Value>>,
}

/// A tag item, with the values a tag of `category_tag` has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TagItem {
    /// Its id, the item's.
    pub id: Uuid,
    /// Its category.
    pub category_id: String,
    /// Its label.
    pub label: String,
    /// Its description.
    pub description: Option<String>,
    /// Its slug.
    pub slug: Option<String>,
    /// Its weight.
    pub weight: i16,
    /// Its parents, by id.
    pub parent_ids: Vec<Uuid>,
    /// When it was made, unix seconds.
    pub created: i64,
    /// When it was last changed, unix seconds.
    pub changed: i64,
}

/// Where a page of a category's tags in order ends: the last tag's weight,
/// label and id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagCursor {
    /// The weight as the order reads it, a decimal number in its exact
    /// text: an import may have stored one with a fraction no float holds.
    pub weight: String,
    /// The label.
    pub label: String,
    /// The id.
    pub id: Uuid,
}

/// One page of a category's tags in order.
#[derive(Debug, Clone)]
pub struct TagPage {
    /// The tags.
    pub tags: Vec<TagItem>,
    /// Where the next page starts, when the page was full.
    pub next: Option<TagCursor>,
}

/// Why a tag write was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagRefused {
    /// No such category on this site, or the workflow stages.
    CategoryNotFound,
    /// The writer may not do this.
    Denied,
    /// A tag row with no category: only [`ItemService::create_tag`] makes
    /// one.
    NoCategory,
    /// The category's tag type is not a type of kind tag.
    NoTagType,
    /// The category was given another tag type after the values were judged.
    TypeChanged,
}

impl std::fmt::Display for TagRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::CategoryNotFound => "Category not found",
            Self::Denied => "access denied",
            Self::NoCategory => "A tag is made in a category",
            Self::NoTagType => "This category's tag type is not a tag type",
            Self::TypeChanged => {
                "This category was given another tag type in the meantime. Open the form again."
            }
        })
    }
}

impl std::error::Error for TagRefused {}

// ---------------------------------------------------------------------------
// The reads, as SQL
// ---------------------------------------------------------------------------

/// The weight as the order index reads it: a number, 0 for anything else.
const WEIGHT_SQL: &str =
    "COALESCE(trovato_field_numeric(COALESCE(i.fields->'weight'->'value', i.fields->'weight')), 0)";

/// The slug as the unique index reads it, in either stored shape.
const SLUG_SQL: &str = "COALESCE(i.fields->'slug'->>'value', i.fields->>'slug')";

/// The columns of a [`TagRow`], over `item i`.
fn columns() -> String {
    format!(
        "i.id, i.category_id, i.title, \
         COALESCE(i.fields->'description'->>'value', i.fields->>'description'), {SLUG_SQL}, \
         LEAST(GREATEST(ROUND({WEIGHT_SQL}), -32768), 32767)::smallint, \
         ARRAY(SELECT e.parent_id FROM item_tag_parent e WHERE e.tag_id = i.id \
               ORDER BY e.parent_id), \
         i.created, i.changed"
    )
}

/// The tag `$3` by slug in category `$2` on site `$1`: one read of
/// `idx_item_tag_slug`.
pub fn by_slug_sql() -> String {
    format!(
        "SELECT {} FROM item i WHERE i.category_id = $2 AND i.tenant_id = $1 AND i.kind = 2 \
         AND {SLUG_SQL} = $3",
        columns()
    )
}

/// The tags of category `$2` on site `$1` in order, by weight, label and id,
/// at most `$3` of them; with `after`, those past the weight `$4`, label `$5`
/// and id `$6`. One range of `idx_item_tag_order`, however deep the page. The
/// last column is the weight the order read, for the cursor.
pub fn in_order_sql(after: bool) -> String {
    let past = if after {
        format!(" AND ({WEIGHT_SQL}, i.title, i.id) > ($4::text::numeric, $5::text, $6::uuid)")
    } else {
        String::new()
    };
    format!(
        "SELECT {}, {WEIGHT_SQL}::text FROM item i \
         WHERE i.category_id = $2 AND i.tenant_id = $1 AND i.kind = 2{past} \
         ORDER BY {WEIGHT_SQL}, i.title, i.id LIMIT $3",
        columns()
    )
}

/// The tags of category `$2` on site `$1` whose label starts with `$3`
/// (lower case), in the byte order of their lower cased label, at most `$4`
/// of them. One range of `idx_item_tag_prefix`.
pub fn by_prefix_sql() -> String {
    format!(
        "SELECT {} FROM item i WHERE i.category_id = $2 AND i.tenant_id = $1 AND i.kind = 2 \
         AND lower(i.title) ~>=~ $3 AND lower(i.title) ~<~ ($3 || chr(1114111)) \
         ORDER BY lower(i.title) USING ~<~ LIMIT $4",
        columns()
    )
}

/// The children of tag `$2` on site `$1`, by weight, label and id: one range
/// of `idx_item_tag_parent_parent`, and each child by its key.
pub fn children_sql() -> String {
    format!(
        "SELECT {} FROM item_tag_parent c JOIN item i ON i.id = c.tag_id \
         WHERE c.parent_id = $2 AND i.tenant_id = $1 AND i.kind = 2 \
         ORDER BY {WEIGHT_SQL}, i.title, i.id",
        columns()
    )
}

/// Tag `$2` on site `$1` and every tag below it, each once, the tag first:
/// one range of `idx_item_tag_parent_parent` per tag it reaches, asked as a
/// subquery of each tag so that no plan reads the whole table in a join.
pub fn descendants_sql() -> String {
    "WITH RECURSIVE down(id) AS ( \
         SELECT i.id FROM item i WHERE i.id = $2 AND i.tenant_id = $1 AND i.kind = 2 \
         UNION \
         SELECT unnest(ARRAY(SELECT e.tag_id FROM item_tag_parent e \
                             WHERE e.parent_id = d.id AND e.tenant_id = $1)) FROM down d \
     ) SELECT id FROM down"
        .to_string()
}

/// A tag item as [`columns`] read it.
type TagRow = (
    Uuid,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    i16,
    Vec<Uuid>,
    i64,
    i64,
);

fn tag_of(row: TagRow) -> TagItem {
    let (id, category_id, label, description, slug, weight, parent_ids, created, changed) = row;
    TagItem {
        id,
        category_id: category_id.unwrap_or_default(),
        label,
        description,
        slug,
        weight,
        parent_ids,
        created,
        changed,
    }
}

// ---------------------------------------------------------------------------
// The parents, in every write of a tag row
// ---------------------------------------------------------------------------

/// The parents a tag's field map names. A value that names no item is a
/// [`PARENT_NOT_FOUND`] refusal.
fn parents_in(fields: &Value) -> Result<BTreeSet<Uuid>, InvalidFieldValues> {
    let refused = || {
        InvalidFieldValues(vec![FieldValueError::coded(
            PARENT,
            PARENT_NOT_FOUND,
            "Parents: a parent must be a tag of the same category.",
        )])
    };
    let one = |v: &Value| -> Option<Uuid> {
        let text = match v {
            Value::String(s) => s.as_str(),
            Value::Object(o) => o.get("target_id")?.as_str()?,
            _ => return None,
        };
        Uuid::parse_str(text.trim()).ok()
    };
    match fields.get(PARENT) {
        None | Some(Value::Null) => Ok(BTreeSet::new()),
        Some(Value::Array(values)) => values.iter().map(|v| one(v).ok_or_else(refused)).collect(),
        Some(v) => Ok(BTreeSet::from([one(v).ok_or_else(refused)?])),
    }
}

fn refusal(code: &'static str, message: &str) -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::coded(PARENT, code, message)]).into()
}

/// A relation of every statement that locks a category for a tag write: it
/// waits for the statements deleting sites
/// ([`crate::models::ItemType::wait_for_site_deletions`]), and no row is locked
/// before it answered, since rows are locked last. A statement deleting a site
/// takes every category of it, so a write that held one and waited for another
/// row of the site would stand in its way. `OFFSET 0` keeps it a subquery.
const AFTER_SITE_DELETIONS: &str =
    "(SELECT pg_advisory_xact_lock_shared(96, 1) OFFSET 0) site_deletions";

/// Lock the category of the tag item `id` (`FOR NO KEY UPDATE`) and read its
/// `hierarchy`, with the tag's category and site. `None` when the row has no
/// category.
async fn lock_category_of(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<(String, Uuid, i16)>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT c.id, i.tenant_id, c.hierarchy FROM {AFTER_SITE_DELETIONS} \
         CROSS JOIN item i \
         JOIN category c ON c.id = i.category_id AND c.tenant_id = i.tenant_id \
         WHERE i.id = $1{} FOR NO KEY UPDATE OF c",
        crate::tenant_scope::sql_filter("i.tenant_id")
    )))
    .bind(id)
    .fetch_optional(conn)
    .await
    .context("failed to lock the tag's category")
}

/// Lock the category of the stored tag item `id`, when it is one, before
/// any lock on the item's own row: the order every tag write takes, so a
/// writer that locks the row first (config import) never waits on an edit
/// that holds the category while the edit waits on it. Nothing for any other
/// item.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn lock_category_first(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    lock_category_of(conn, id).await.map(|_| ())
}

/// The parent edges of one write of the tag row `new`
/// ([`crate::content::item_write::apply_row_effects`], for a row of kind
/// tag): its `parent` field judged by the rules in [the module
/// docs](self) and written to `item_tag_parent`, in the write's transaction.
/// A write whose parents are as they were runs no statement; any other locks
/// the category first.
///
/// # Errors
///
/// [`InvalidFieldValues`] on the `parent` field, [`TagRefused::NoCategory`]
/// for a tag row with no category its site sees, or a statement's failure;
/// the caller rolls back.
pub(crate) async fn row_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: ItemRow<'_>,
) -> Result<()> {
    let wanted = parents_in(new.fields)?;
    let held = old.map(|o| parents_in(o.fields).unwrap_or_default());
    if held.as_ref() == Some(&wanted) {
        return Ok(());
    }
    let Some((category, tenant, hierarchy)) = lock_category_of(conn, new.id).await? else {
        return Err(TagRefused::NoCategory.into());
    };
    if wanted.is_empty() {
        if held.is_some() {
            write_edges(conn, new.id, tenant, &wanted).await?;
        }
        return Ok(());
    }
    match hierarchy {
        0 => {
            return Err(refusal(
                FLAT,
                "Parents: this category's tags have no parent.",
            ));
        }
        1 if wanted.len() > 1 => {
            return Err(refusal(
                ONE_PARENT,
                "Parents: a tag of this category has one parent at most.",
            ));
        }
        _ => {}
    }
    if wanted.contains(&new.id) {
        return Err(refusal(CYCLE, "Parents: a tag cannot be its own ancestor."));
    }
    let ids: Vec<Uuid> = wanted.iter().copied().collect();
    let found: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item WHERE id = ANY($1) AND kind = 2 \
         AND category_id = $2 AND tenant_id = $3",
    )
    .bind(&ids)
    .bind(&category)
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await
    .context("failed to read the tag's parents")?;
    if usize::try_from(found).unwrap_or(0) != ids.len() {
        return Err(refusal(
            PARENT_NOT_FOUND,
            "Parents: a parent must be a tag of the same category.",
        ));
    }
    if old.is_some() {
        // Under the category's lock: no other change of this category's tree
        // can commit between this read and this write.
        let cycle: bool = sqlx::query_scalar(
            "WITH RECURSIVE up(id) AS ( \
                 SELECT unnest($1::uuid[]) \
                 UNION \
                 SELECT unnest(ARRAY(SELECT e.parent_id FROM item_tag_parent e \
                                     WHERE e.tag_id = up.id AND e.tenant_id = $3)) FROM up \
             ) SELECT EXISTS (SELECT 1 FROM up WHERE id = $2)",
        )
        .bind(&ids)
        .bind(new.id)
        .bind(tenant)
        .fetch_one(&mut *conn)
        .await
        .context("failed to read the tag's ancestors")?;
        if cycle {
            return Err(refusal(CYCLE, "Parents: a tag cannot be its own ancestor."));
        }
    }
    write_edges(conn, new.id, tenant, &wanted).await
}

/// The tags `children` lost a parent with its item, whose delete
/// ([`Item::delete_in`], every delete's) took their edges: each one's `parent`
/// field, the source the edges are an index of, becomes the parents its edges
/// still name, whatever shape it held them in. Each change is a version of
/// the child, made current, as every write of an item's words is: the
/// child's current revision holds what its row holds, and an edit expecting
/// the revision from before the delete is refused.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn forget_parent(conn: &mut PgConnection, children: &[Uuid]) -> Result<()> {
    let changed: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
        "UPDATE item c SET fields = CASE \
             WHEN EXISTS (SELECT 1 FROM item_tag_parent e WHERE e.tag_id = c.id) \
             THEN jsonb_set(c.fields, '{{parent}}', \
                  (SELECT jsonb_agg(e.parent_id::text ORDER BY e.parent_id) \
                   FROM item_tag_parent e WHERE e.tag_id = c.id)) \
             ELSE c.fields - 'parent' END \
         WHERE c.id = ANY($1) AND c.kind = 2{} RETURNING c.id",
        crate::tenant_scope::sql_filter("c.tenant_id")
    )))
    .bind(children)
    .fetch_all(&mut *conn)
    .await
    .context("failed to drop a deleted tag from its children's parents")?;
    if changed.is_empty() {
        return Ok(());
    }
    let revisions: Vec<Uuid> = changed.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query("SELECT keep_item_words($1, $2, $3, $4, TRUE)")
        .bind(&changed)
        .bind(&revisions)
        .bind(chrono::Utc::now().timestamp())
        .bind("A parent of this tag was deleted.")
        .execute(conn)
        .await
        .context("failed to record the children's new parents as versions")?;
    Ok(())
}

/// Make tag `id`'s rows of `item_tag_parent` exactly `parents`.
async fn write_edges(
    conn: &mut PgConnection,
    id: Uuid,
    tenant: Uuid,
    parents: &BTreeSet<Uuid>,
) -> Result<()> {
    let ids: Vec<Uuid> = parents.iter().copied().collect();
    sqlx::query(
        "WITH gone AS (DELETE FROM item_tag_parent WHERE tag_id = $1 AND tenant_id = $3 \
                       AND NOT parent_id = ANY($2)) \
         INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id) \
         SELECT $1, p, $3 FROM unnest($2::uuid[]) p ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(&ids)
    .bind(tenant)
    .execute(conn)
    .await
    .context("failed to write the tag's parents")?;
    Ok(())
}

/// Lock category `id` of this request's site (of the main site outside a
/// request), the first statement of a tag write: its tag type, `None` when the
/// site has no such category, or has none any more. `FOR NO KEY UPDATE`, which two tag writes of one category
/// cannot both hold, and which lets a row that names the category (a tag of
/// `category_tag`) be written meanwhile.
async fn lock_category(conn: &mut PgConnection, id: &str) -> Result<Option<String>> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT c.tag_type FROM {AFTER_SITE_DELETIONS} CROSS JOIN category c \
         WHERE c.id = $1 AND c.tenant_id = $2 FOR NO KEY UPDATE OF c"
    )))
    .bind(id)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(conn)
    .await
    .context("failed to lock the category")
}

/// Refuse to give the category `id` of the site `tenant` the tag type `wanted` in
/// place of `has` while it has a tag. The caller holds the category's lock, which
/// every new tag waits for.
///
/// # Errors
///
/// [`CategoryRefused::HasTags`]; or the statement's failure.
pub(crate) async fn refuse_type_under_tags(
    conn: &mut PgConnection,
    tenant: Uuid,
    id: &str,
    has: &str,
    wanted: &str,
) -> Result<()> {
    if has == wanted {
        return Ok(());
    }
    let tags: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM item WHERE tenant_id = $1 AND category_id = $2 AND kind = $3)",
    )
    .bind(tenant)
    .bind(id)
    .bind(super::kind::TAG_CODE)
    .fetch_one(conn)
    .await
    .context("failed to look for the category's tags")?;
    if tags {
        return Err(CategoryRefused::HasTags {
            id: id.to_string(),
            has: has.to_string(),
            wanted: wanted.to_string(),
        }
        .into());
    }
    Ok(())
}

/// Give the category `id` of this request's site (of the main site outside a
/// request) the tag type `wanted`, which the caller knows to be a type of kind tag
/// there. Nothing is written when it has that type.
///
/// # Errors
///
/// [`CategoryRefused::HasTags`] for a category with tags of another type,
/// [`TagRefused::CategoryNotFound`]; or a statement's failure.
pub(crate) async fn set_tag_type(pool: &sqlx::PgPool, id: &str, wanted: &str) -> Result<()> {
    let tenant = crate::tenant_scope::write_tenant();
    let mut tx = pool.begin().await.context("failed to start a category")?;
    let Some(has) = lock_category(&mut tx, id).await? else {
        return Err(TagRefused::CategoryNotFound.into());
    };
    if has == wanted {
        return Ok(());
    }
    refuse_type_under_tags(&mut tx, tenant, id, &has, wanted).await?;
    sqlx::query("UPDATE category SET tag_type = $3 WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(id)
        .bind(wanted)
        .execute(&mut *tx)
        .await
        .context("failed to set the category's tag type")?;
    tx.commit().await.context("failed to commit a category")
}

/// A slug the unique index refused, as the `unique` refusal of the `slug`
/// field; any other error as it is.
fn slug_refusal(e: anyhow::Error) -> anyhow::Error {
    let taken = e.chain().any(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()
            .and_then(|s| s.as_database_error())
            .is_some_and(|d| d.constraint() == Some(SLUG_INDEX))
    });
    if taken {
        InvalidFieldValues(vec![FieldValueError::coded(
            SLUG,
            crate::content::unique::UNIQUE,
            "Slug: another tag of this category has this slug.",
        )])
        .into()
    } else {
        e
    }
}

/// The weight a tag's stored fields hold, as [`columns`] reads it: a number
/// in either stored shape, rounded into a smallint, 0 for anything else.
fn stored_weight(fields: &Value) -> i16 {
    let value = match fields.get(WEIGHT) {
        Some(Value::Object(o)) => o.get("value"),
        other => other,
    };
    let number = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    // Clamped into the range first, so the cast is exact.
    #[allow(clippy::cast_possible_truncation)]
    number.map_or(0, |n| {
        n.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
    })
}

/// The tag item `id` of this request's site as the term taps announce it
/// ([`crate::gather::term_taps`]), with its site: what [`ItemService::tag`]
/// reads, in one statement. `None` for an item that is no tag, or gone.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn term_row(pool: &sqlx::PgPool, id: Uuid) -> Result<Option<(TagItem, Uuid)>> {
    type Row = (
        Uuid,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        i16,
        Vec<Uuid>,
        i64,
        i64,
        Uuid,
    );
    let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {}, i.tenant_id FROM item i WHERE i.id = $1 AND i.kind = 2 \
         AND i.category_id IS NOT NULL{}",
        columns(),
        crate::tenant_scope::sql_filter("i.tenant_id")
    )))
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("failed to read a tag")?;
    Ok(row.map(|r| (tag_of((r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8)), r.9)))
}

/// The fields of a tag's values, in the shapes the `tag` type stores.
fn fields_of(
    description: Option<&str>,
    slug: Option<&str>,
    weight: i16,
    parents: &[Uuid],
) -> Value {
    let mut fields = json!({ WEIGHT: weight });
    if let Some(description) = description.filter(|d| !d.is_empty()) {
        fields[DESCRIPTION] = json!(description);
    }
    if let Some(slug) = slug.filter(|s| !s.is_empty()) {
        fields[SLUG] = json!(slug);
    }
    if !parents.is_empty() {
        let mut ids: Vec<String> = parents.iter().map(Uuid::to_string).collect();
        ids.sort();
        ids.dedup();
        fields[PARENT] = json!(ids);
    }
    fields
}

// ---------------------------------------------------------------------------
// The write itself, shared by every writer of a tag
// ---------------------------------------------------------------------------

/// The fields an edit `change` makes of a tag's `stored` fields: what it
/// names, the rest as stored. The tag's other fields (of a site's own tag
/// type) stay as they are, the description too when the change names none,
/// and parents the change does not name are the stored ones: a parent deleted
/// meanwhile is not written back.
fn edited_fields(stored: &Value, change: &TagChange) -> Value {
    let stored_tag = |name: &str| -> Option<String> {
        match stored.get(name) {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Object(o)) => o.get("value")?.as_str().map(str::to_string),
            _ => None,
        }
    };
    let slug = match &change.slug {
        Some(s) if s.is_empty() => None,
        Some(s) => Some(s.clone()),
        None => stored_tag(SLUG),
    };
    let weight = change.weight.unwrap_or_else(|| stored_weight(stored));
    let parents: Vec<Uuid> = match &change.parent_ids {
        Some(parents) => parents.clone(),
        None => parents_in(stored)
            .map(|p| p.into_iter().collect())
            .unwrap_or_default(),
    };
    let mut fields = stored.clone();
    if !fields.is_object() {
        fields = json!({});
    }
    if let Some(map) = fields.as_object_mut() {
        let kept_description = match &change.description {
            None => map.get(DESCRIPTION).cloned(),
            Some(_) => None,
        };
        for name in [DESCRIPTION, SLUG, PARENT, WEIGHT] {
            map.remove(name);
        }
        if let Value::Object(values) = fields_of(
            change.description.as_deref(),
            slug.as_deref(),
            weight,
            &parents,
        ) {
            map.extend(values);
        }
        if let Some(description) = kept_description {
            map.insert(DESCRIPTION.to_string(), description);
        }
    }
    if let Some(extra) = &change.fields {
        put_extra_fields(&mut fields, extra);
    }
    fields
}

/// Write the new tag item `id` of `category_id`, of type `tag_type`, in one
/// transaction: the category locked first, a slug from `label` when
/// `choose_slug` and `fields` holds none, the row with its revision and its
/// parents (`row_effects`). The
/// write of [`ItemService::create_tag`] once it has judged the writer and the
/// values, and of the kernel's own writers, which decided theirs
/// ([`crate::models::Tag`], config import). No tap: the caller sends it.
///
/// # Errors
///
/// [`TagRefused::TypeChanged`] when the category has another tag type than
/// `tag_type` by now, [`InvalidFieldValues`] on the parents or the slug, with
/// nothing written; or a statement's failure.
pub(crate) async fn insert_tag_item(
    pool: &sqlx::PgPool,
    id: Uuid,
    category_id: &str,
    tag_type: String,
    label: String,
    mut fields: Value,
    refs: Option<&super::file_refs::FileReferences>,
    choose_slug: bool,
) -> Result<()> {
    let mut tx = pool.begin().await.context("failed to start a tag")?;
    match lock_category(&mut tx, category_id).await? {
        Some(now) if now == tag_type => {}
        // The values were judged by the type it had.
        Some(_) => return Err(TagRefused::TypeChanged.into()),
        // Deleted since the caller read it.
        None => return Err(TagRefused::CategoryNotFound.into()),
    }
    let has_slug = fields
        .get(SLUG)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if choose_slug
        && !has_slug
        && let Some(free) = ItemService::free_tag_slug(&mut tx, category_id, &label).await?
    {
        fields[SLUG] = json!(free);
    }
    let owned = match refs {
        Some(_) => None,
        None => own_refs(&mut tx, &tag_type, &fields).await?,
    };
    let refs = refs.or(owned.as_ref());
    let input = CreateItem {
        item_type: tag_type,
        title: label,
        // A tag has no author, as a tag of `category_tag` had none: the
        // anonymous account stands in, on every site.
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(fields),
        stage_id: Some(LIVE_STAGE_ID),
        language: None,
        log: None,
    };
    Item::create_in(
        &mut tx,
        id,
        input,
        &crate::content::item_alias::AliasWrite::Keep,
        refs,
        None,
        None,
        None,
        None,
        Some(crate::content::media::Adoption {
            storage: None,
            media: None,
        }),
        Some(crate::models::item::Place::Category(category_id)),
    )
    .await
    .map_err(slug_refusal)?;
    tx.commit()
        .await
        .map_err(|e| slug_refusal(anyhow::Error::from(e)))
        .context("failed to commit a tag")?;
    Ok(())
}

/// Write the stored tag item `item` with `title` and `fields`, in one
/// transaction: its category locked first, then its row; when another write
/// changed the row meanwhile, `edited` builds the fields again on what it
/// stored. Only while the tag is at revision `expected` (`RevisionChanged`
/// otherwise). `false` when the row is gone. The write of
/// [`ItemService`]'s tag edits once they have judged the writer and the
/// values (`refs`, `check`), and of the kernel's own writers, which pass
/// neither. No tap and no cache: the caller's.
///
/// # Errors
///
/// [`TagRefused::NoCategory`], [`InvalidFieldValues`] on the parents or the
/// slug, `RevisionChanged`, with nothing written; or a statement's failure.
#[allow(clippy::too_many_arguments)] // The two checks are the caller's, as `Item::update_in` takes them.
pub(crate) async fn edit_tag_item(
    pool: &sqlx::PgPool,
    item: &Item,
    title: String,
    mut fields: Value,
    edited: impl Fn(&Value) -> Value,
    expected: Option<Uuid>,
    refs: Option<&super::file_refs::FileReferences>,
    check: Option<&super::item_checks::LockedCheck>,
) -> Result<bool> {
    let mut tx = pool.begin().await.context("failed to start a tag edit")?;
    // The category first, then the tag's own row: the order every tag write
    // takes.
    if lock_category_of(&mut tx, item.id).await?.is_none() {
        return Err(TagRefused::NoCategory.into());
    }
    let Some(current) = Item::lock_row(&mut tx, item.id).await? else {
        return Ok(false);
    };
    if current.fields != item.fields {
        fields = edited(&current.fields);
    }
    let owned = match refs {
        Some(_) => None,
        None => own_refs(&mut tx, &item.item_type, &fields).await?,
    };
    let refs = refs.or(owned.as_ref());
    let input = UpdateItem {
        title: Some(title),
        status: None,
        promote: None,
        sticky: None,
        fields: Some(fields),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    };
    let found = Item::update_in(
        &mut tx,
        item.id,
        Uuid::nil(),
        input,
        &crate::content::item_alias::AliasWrite::Keep,
        refs,
        None,
        None,
        check,
        Some(crate::content::media::Adoption {
            storage: None,
            media: None,
        }),
        expected,
        None,
        None,
        None,
    )
    .await
    .map_err(slug_refusal)?;
    if !found {
        return Ok(false);
    }
    tx.commit()
        .await
        .map_err(|e| slug_refusal(anyhow::Error::from(e)))
        .context("failed to commit a tag edit")?;
    Ok(true)
}

/// What [`delete_tag_items`] removed: the tags, and the tags they leave
/// that stay, which lost a parent.
#[derive(Debug, Default)]
pub(crate) struct TagsDeleted {
    /// The tags deleted.
    pub(crate) tags: Vec<Uuid>,
    /// The tags left without one of their parents.
    pub(crate) children: Vec<Uuid>,
    /// The translations that went with the tags.
    pub(crate) translations: Vec<Uuid>,
}

impl TagsDeleted {
    /// Tell plugins, after the commit: each tag's delete, then each child's
    /// change (`tap_categories_term_delete`, `_update`), as a delete of one
    /// tag does.
    pub(crate) async fn announce(&self, pool: &sqlx::PgPool) {
        // The category service's tag lists read the tag items: every server's.
        crate::gather::category_service::bump_site();
        crate::menu::invalidate_config_menus();
        for tag in &self.tags {
            crate::gather::term_taps::deleted(*tag).await;
        }
        for child in &self.children {
            crate::gather::term_taps::item_updated(pool, *child).await;
        }
    }
}

/// What [`delete_tag_items`] deletes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TagDelete<'a> {
    /// One tag item of this request's site.
    Tag(Uuid),
    /// A category of this request's site, with every tag of it.
    Category(&'a str),
}

/// Delete a tag item of this request's site, or a category with every tag of
/// it, in one transaction: the delete of one tag
/// ([`ItemService::delete_tag`]) and of a category, which takes its tags
/// through this same code, so their counts, their links and their children's
/// parents are right. Each tag's category is locked before its row; a child
/// that stays loses the tag as a parent, in its field too
/// ([`Item::delete_in`]). The `tagged` count of a tag goes with it. An id
/// that is not a tag item is left alone.
///
/// A category is this request's site's own, the main site's outside a request,
/// and that site's tags in it go with it, each in the site's scope, so what goes
/// with a tag (its addresses, its menu links) is that site's. Another site's
/// category of the name keeps its tags. Its tags are read under its lock, which every write of a new
/// tag waits for, so none made meanwhile goes with the category's row alone.
/// Nothing changes when the site has no such category.
///
/// `None` when nothing was deleted: no such tag, and no such category. The
/// caller announces what went ([`TagsDeleted::announce`]) after this
/// returns.
///
/// # Errors
///
/// A statement's failure, with nothing deleted.
pub(crate) async fn delete_tag_items(
    pool: &sqlx::PgPool,
    what: TagDelete<'_>,
) -> Result<Option<TagsDeleted>> {
    let mut tx = pool.begin().await.context("failed to start a tag delete")?;
    // Each tag with the scope it is deleted in.
    let mut tags = Vec::new();
    if let TagDelete::Tag(id) = what {
        tags.push((id, crate::tenant_scope::current()));
    }
    let tenant = crate::tenant_scope::write_tenant();
    if let TagDelete::Category(category) = what {
        if lock_category(&mut tx, category).await?.is_none() {
            return Ok(None);
        }
        // A statement of its own: what the writer that held the lock committed
        // is in its snapshot.
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE category_id = $1 AND tenant_id = $2 AND kind = 2 \
             ORDER BY id",
        )
        .bind(category)
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await
        .context("failed to read the category's tags")?;
        // The menus of every link that goes with a tag, before the first tag's row: a
        // save of a link holds its menu when it takes a share of its tag's.
        crate::models::menu_link_store::hold_menus_of_links_to(&mut tx, &ids, &[], &[]).await?;
        // The site's own scope outside a request too, so what goes with a tag
        // (its addresses, its menu links) is that site's.
        let scope = crate::tenant_scope::Scope {
            tenant,
            network_host: tenant == DEFAULT_TENANT_ID,
        };
        tags.extend(ids.into_iter().map(|id| (id, Some(scope))));
    }
    let mut gone = TagsDeleted::default();
    let mut left = BTreeSet::new();
    for (id, scope) in tags {
        let deleted = crate::tenant_scope::within(scope, delete_one_tag_item(&mut tx, id)).await?;
        if let Some((translations, children)) = deleted {
            gone.tags.push(id);
            gone.translations.extend(translations);
            left.extend(children);
        }
    }
    let keys: Vec<String> = gone.tags.iter().map(Uuid::to_string).collect();
    if !keys.is_empty() {
        sqlx::query("DELETE FROM item_aggregate WHERE name = $1 AND key = ANY($2)")
            .bind(crate::aggregate::TAGGED)
            .bind(&keys)
            .execute(&mut *tx)
            .await
            .context("failed to remove the counts of the deleted tags")?;
    }
    let category_gone = match what {
        TagDelete::Category(category) => {
            sqlx::query("DELETE FROM category WHERE id = $1 AND tenant_id = $2")
                .bind(category)
                .bind(tenant)
                .execute(&mut *tx)
                .await
                .context("failed to delete the category")?
                .rows_affected()
                > 0
        }
        TagDelete::Tag(_) => false,
    };
    if gone.tags.is_empty() && !category_gone {
        return Ok(None);
    }
    tx.commit().await.context("failed to commit a tag delete")?;
    for tag in &gone.tags {
        left.remove(tag);
    }
    gone.children = left.into_iter().collect();
    Ok(Some(gone))
}

/// Delete the tag item `id` of the current scope's site in `tx`, its
/// category locked first: its translations and the tags it was a parent of.
/// `None`, with nothing done, when `id` is no tag item of the site.
async fn delete_one_tag_item(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> Result<Option<(Vec<Uuid>, Vec<Uuid>)>> {
    // An item that is not a tag has no category: a tag delete never takes it.
    if lock_category_of(tx, id).await?.is_none() {
        return Ok(None);
    }
    // Under the category's lock no child is added or removed meanwhile.
    let children: Vec<Uuid> = sqlx::query_scalar(
        "SELECT tag_id FROM item_tag_parent WHERE parent_id = $1 AND tenant_id = \
         (SELECT tenant_id FROM item WHERE id = $1)",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .context("failed to read a tag's children")?;
    Ok(Item::delete_taking_in(tx, id)
        .await?
        .map(|translations| (translations, children)))
}

/// A tag of this request's site to make, by the kernel's own writers, which
/// decided who may: [`insert_tag_item`] in `new.category_id` with the values
/// of `new`, judged as every tag write judges them. `id` is the tag's, kept
/// by an import. No tap: the caller sends it, once its write is all done.
///
/// # Errors
///
/// [`TagRefused::CategoryNotFound`] for a category the site does not see or
/// the stages, [`TagRefused::NoTagType`], [`InvalidFieldValues`]; or a
/// statement's failure.
pub(crate) async fn create_kernel_tag(
    pool: &sqlx::PgPool,
    id: Uuid,
    new: &NewTag,
    choose_slug: bool,
) -> Result<()> {
    if new.category_id == STAGES_CATEGORY {
        return Err(TagRefused::CategoryNotFound.into());
    }
    let tag_type: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT c.tag_type FROM category c \
         JOIN LATERAL item_type_of($2, c.tag_type) y ON y.kind = 'tag' \
         WHERE c.id = $1{}",
        crate::tenant_scope::sql_filter_tenant_strict("c.tenant_id")
    )))
    .bind(&new.category_id)
    // The type as the request's site reads it.
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(pool)
    .await
    .context("failed to read the category's tag type")?;
    let Some(tag_type) = tag_type else {
        let found = Category::find_by_id(pool, &new.category_id).await?;
        return Err(if found.is_some() {
            TagRefused::NoTagType
        } else {
            TagRefused::CategoryNotFound
        }
        .into());
    };
    let mut fields = fields_of(
        new.description.as_deref(),
        new.slug.as_deref(),
        new.weight.unwrap_or(0),
        &new.parent_ids,
    );
    put_extra_fields(&mut fields, &new.fields);
    insert_tag_item(
        pool,
        id,
        &new.category_id,
        tag_type,
        new.label.clone(),
        fields,
        None,
        choose_slug,
    )
    .await
}

/// The files the values `fields` of a tag of `tag_type` reference, for a
/// kernel writer that passed none (a config import, [`crate::models::Tag`]):
/// `None`, with no statement, when no text of them holds a file address;
/// otherwise read with the type's field definitions (one statement), so the
/// files get their media items as any item's do.
async fn own_refs(
    conn: &mut sqlx::PgConnection,
    tag_type: &str,
    fields: &Value,
) -> Result<Option<super::file_refs::FileReferences>> {
    if crate::file::address::Named::in_value(fields).is_empty() {
        return Ok(None);
    }
    let definitions = super::file_refs::load_field_definitions(conn, tag_type).await?;
    Ok(Some(super::file_refs::extract_file_references(
        fields,
        &definitions,
    )))
}

/// One parent a tag gains or loses, the others as they are.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ParentChange {
    /// The tag is under this one too.
    Add(Uuid),
    /// The tag is not under this one any more.
    Remove(Uuid),
}

/// Add one parent to the tag item `id`, or take one away, as
/// [`change_kernel_tag`] edits it. The change is made to the parents the tag
/// has when it is written, so of two such changes at once neither undoes the
/// other.
///
/// # Errors
///
/// As [`change_kernel_tag`].
pub(crate) async fn change_kernel_parent(
    pool: &sqlx::PgPool,
    id: Uuid,
    parent: ParentChange,
) -> Result<bool> {
    edit_kernel_tag(pool, id, None, |stored| {
        let mut parents = parents_in(stored).unwrap_or_default();
        match parent {
            ParentChange::Add(p) => parents.insert(p),
            ParentChange::Remove(p) => parents.remove(&p),
        };
        let change = TagChange {
            parent_ids: Some(parents.into_iter().collect()),
            ..Default::default()
        };
        edited_fields(stored, &change)
    })
    .await
}

/// An edit of the tag item `id` of this request's site by the kernel's own
/// writers, which decided who may: what `change` names, the rest as stored,
/// built again when another edit came between. `false` for no such tag.
/// No tap: the caller sends it.
///
/// # Errors
///
/// As [`edit_tag_item`]; a tag in a stage is refused.
pub(crate) async fn change_kernel_tag(
    pool: &sqlx::PgPool,
    id: Uuid,
    change: &TagChange,
) -> Result<bool> {
    edit_kernel_tag(pool, id, change.label.as_deref(), |stored| {
        edited_fields(stored, change)
    })
    .await
}

/// [`change_kernel_tag`] with the label it sets, if any, and what makes the
/// new fields of the stored ones, called again on what another edit stored.
async fn edit_kernel_tag(
    pool: &sqlx::PgPool,
    id: Uuid,
    label: Option<&str>,
    edited: impl Fn(&Value) -> Value,
) -> Result<bool> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let item: Option<Item> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
             comment_mode, kind FROM item WHERE id = $1 AND kind = 2 \
             AND category_id IS NOT NULL{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to read a tag")?;
        let Some(item) = item else {
            return Ok(false);
        };
        if item.stage_id != LIVE_STAGE_ID {
            return Err(super::kind::LiveOnly {
                kind: TAG_KIND.to_string(),
            }
            .into());
        }
        let title = label.unwrap_or(&item.title).to_string();
        let fields = edited(&item.fields);
        match edit_tag_item(
            pool,
            &item,
            title,
            fields,
            &edited,
            item.current_revision_id,
            None,
            None,
        )
        .await
        {
            Err(e)
                if attempt < EDIT_ATTEMPTS
                    && e.downcast_ref::<crate::models::item::RevisionChanged>()
                        .is_some() =>
            {
                continue;
            }
            Ok(true) => {
                crate::cache::generation::bump(crate::cache::generation::CacheKind::Items);
                return Ok(true);
            }
            other => return other,
        }
    }
}

/// [`ItemService::tags_by_prefix`] on `pool`: at most `limit` (up to
/// [`MAX_LIMIT`]) tags of `category` on this request's site whose label starts
/// with `prefix`, whatever its case, in the order of their lower cased label.
/// One range of `idx_item_tag_prefix`.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn tags_by_prefix_in(
    pool: &sqlx::PgPool,
    category: &str,
    prefix: &str,
    limit: usize,
) -> Result<Vec<TagItem>> {
    let limit = limit.clamp(1, MAX_LIMIT);
    let rows: Vec<TagRow> = sqlx::query_as(AssertSqlSafe(by_prefix_sql()))
        .bind(crate::tenant_scope::write_tenant())
        .bind(category)
        .bind(prefix.to_lowercase())
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(pool)
        .await
        .context("failed to read tags by prefix")?;
    Ok(rows.into_iter().map(tag_of).collect())
}

// ---------------------------------------------------------------------------
// ItemService
// ---------------------------------------------------------------------------

impl ItemService {
    /// The category `id` a tag of this request's site may be made in, with
    /// its tag type: `None` for one the site does not see, and for the
    /// workflow stages.
    async fn tag_category(&self, id: &str) -> Result<Option<(Category, String)>> {
        if id == STAGES_CATEGORY {
            return Ok(None);
        }
        let Some(category) = Category::find_by_id(&self.inner.pool, id).await? else {
            return Ok(None);
        };
        let tag_type: String =
            sqlx::query_scalar("SELECT tag_type FROM category WHERE id = $1 AND tenant_id = $2")
                .bind(id)
                .bind(crate::tenant_scope::write_tenant())
                .fetch_one(&self.inner.pool)
                .await
                .context("failed to read the category's tag type")?;
        Ok(Some((category, tag_type)))
    }

    /// The tag type of `category` as this request's site reads it, the type
    /// its tags are made of; `None` for a category the site does not see and
    /// for the workflow stages.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn tag_type_of(&self, category: &str) -> Result<Option<String>> {
        Ok(self
            .tag_category(category)
            .await?
            .map(|(_, tag_type)| tag_type))
    }

    /// Whether `user` may do `operation` on the tags of `category`, by the tag
    /// rule ([`crate::access::tag`]): the create check, which has no item.
    /// `owner_key` is the owner route's key the writer came by
    /// ([`NewTag::owner_key`]).
    pub async fn may_write_tags(
        &self,
        category: &Category,
        operation: &str,
        owner_key: Option<&str>,
        user: &UserContext,
    ) -> bool {
        let mut facts = crate::access::AccessFacts {
            operation: operation.to_string(),
            viewer: crate::access::ViewerFacts::of(user),
            item: crate::access::ItemFacts {
                id: Uuid::nil(),
                item_type: TAG_TYPE.to_string(),
                author_id: user.id,
                published: true,
                kind: TAG_CODE,
                used_by_viewable: false,
                host_viewable: false,
                tag_owned: false,
                owner_permission: false,
                menu_permission: None,
                target_viewable: false,
                original: None,
                tile_permission: None,
                account_active: false,
            },
            stage: crate::access::StageFacts::live(),
            groups: crate::access::GroupAccessFacts::none(),
            plugins: Vec::new(),
        };
        if crate::access::decide::step_bypass(&facts).is_none() {
            self.owner_facts(category, user, &mut facts, owner_key)
                .await;
        }
        crate::access::decide_item_access(&facts).allowed
    }

    /// What the tag rule reads of a tag's category beside the item: whether a
    /// plugin's owner owns it, whether the viewer holds the owner's declared
    /// permission, and the owner plugin's answer for the operation (a `view`
    /// asks `view`, anything else `administer terms`).
    ///
    /// A `view` names the owner by its stored id, as the category read routes
    /// do. `administer terms` names it as its owner route does, by the route's
    /// key, which the plugin resolves to an owner: `owner_key` when the writer
    /// came by that route, else the stored id. Either way only a grant for the
    /// owner the category names counts.
    pub(super) async fn owner_facts(
        &self,
        category: &Category,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
        owner_key: Option<&str>,
    ) {
        use crate::access::PluginVerdict;
        use crate::content::owned_vocabulary as owned;
        let Some((owner_type, owner_id)) = category.owner() else {
            return;
        };
        facts.item.tag_owned = true;
        let owners = owned::owners_of(self.inner.dispatcher.runtime());
        let Some(owner) = owners.iter().find(|o| o.decl.owner_type == owner_type) else {
            // No loaded plugin declares the owner: no permission, no answer.
            return;
        };
        facts.item.owner_permission = owner
            .decl
            .permission
            .as_deref()
            .is_some_and(|p| user.has_permission(p));
        let view = facts.operation == "view";
        let (operation, key) = if view {
            (owned::VIEW, owner_id)
        } else {
            (owned::ADMINISTER_TERMS, owner_key.unwrap_or(owner_id))
        };
        let answer = owned::ask_owner(
            &self.inner.dispatcher,
            self.tap_state(user),
            owner,
            key,
            operation,
            user,
        )
        .await;
        let verdict = match answer {
            Ok(Some(a)) if a.access == "deny" => PluginVerdict::Deny,
            Ok(Some(a)) if a.owner_id.as_deref().is_none_or(str::is_empty) => {
                // No such owner: refused, as an owner route answers 404.
                PluginVerdict::Deny
            }
            Ok(Some(a)) if a.access == "grant" && a.owner_id.as_deref() == Some(owner_id) => {
                PluginVerdict::Grant
            }
            Ok(_) => PluginVerdict::Neutral,
            Err(()) => PluginVerdict::Deny,
        };
        // A credential narrower than the account is opened nothing by a
        // plugin; a Deny still holds. A view is never refused by one.
        let counted = match verdict {
            PluginVerdict::Grant if user.is_scope_limited() => None,
            PluginVerdict::Deny if view => None,
            v => Some(v),
        };
        facts.plugins = counted.into_iter().collect();
    }

    /// The tag rule's facts of the tag item `item` past the stage: its
    /// category's owner facts ([`Self::owner_facts`]), asked with `owner_key`.
    pub(super) async fn tag_access_facts(
        &self,
        item: &Item,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
        owner_key: Option<&str>,
    ) -> Result<()> {
        let category = Category::of_tag(&self.inner.pool, item.id).await?;
        match category {
            Some(category) => self.owner_facts(&category, user, facts, owner_key).await,
            // A tag with no category is closed: as an owned one with no answer
            // and no permission.
            None => facts.item.tag_owned = true,
        }
        Ok(())
    }

    /// Whether `user` may do `operation` to the tag item `item`:
    /// [`Self::check_access`], with the owner asked by `owner_key` when the
    /// writer came by its owner route.
    async fn may_tag(
        &self,
        item: &Item,
        operation: &str,
        owner_key: Option<&str>,
        user: &UserContext,
    ) -> Result<bool> {
        // A tag is Live only; one in a stage is decided by the whole rule.
        if owner_key.is_none() || item.stage_id != LIVE_STAGE_ID {
            return self.check_access(item, operation, user).await;
        }
        let mut facts = crate::access::AccessFacts {
            operation: operation.to_string(),
            viewer: crate::access::ViewerFacts::of(user),
            item: crate::access::ItemFacts::of(item),
            stage: crate::access::StageFacts::live(),
            groups: crate::access::GroupAccessFacts::none(),
            plugins: Vec::new(),
        };
        if crate::access::decide::step_bypass(&facts).is_none() {
            self.tag_access_facts(item, user, &mut facts, owner_key)
                .await?;
        }
        Ok(crate::access::decide_item_access(&facts).allowed)
    }

    /// A slug for `label` that no tag of `category` on this site has: the
    /// label's own, else the first free of `label-1`, `label-2`, ..., as a
    /// tag of `category_tag` gets one; `None` when the label slugifies to
    /// nothing. Read on `conn` under the category's lock, so two tags made at
    /// once never pick one slug. One statement for the slugs taken.
    async fn free_tag_slug(
        conn: &mut PgConnection,
        category: &str,
        label: &str,
    ) -> Result<Option<String>> {
        let mut base = crate::services::pathauto::slugify(label);
        if base.len() > SLUG_MAX {
            base.truncate(SLUG_MAX);
            base = base.trim_end_matches('-').to_string();
        }
        if base.is_empty() {
            return Ok(None);
        }
        let taken: std::collections::HashSet<String> =
            sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
                "SELECT {SLUG_SQL} FROM item i WHERE i.category_id = $2 AND i.tenant_id = $1 \
                 AND ({SLUG_SQL} = $3 OR {SLUG_SQL} LIKE $3 || '-%')"
            )))
            .bind(crate::tenant_scope::write_tenant())
            .bind(category)
            .bind(&base)
            .fetch_all(conn)
            .await
            .context("failed to read the slugs a category has")?
            .into_iter()
            .collect();
        if !taken.contains(&base) {
            return Ok(Some(base));
        }
        Ok((1_u64..)
            .map(|n| format!("{base}-{n}"))
            .find(|candidate| !taken.contains(candidate)))
    }

    /// Make a tag item in `new.category_id`, with its parents, in one
    /// transaction.
    ///
    /// `user` needs the tag rule's create ([`Self::may_write_tags`]), and may
    /// attach no file they may not view. The values are judged by the `tag`
    /// type's field checks, the parents by the rules in [the module
    /// docs](self), the slug by its unique index. Plugins hear of it through
    /// `tap_categories_term_insert`, after the commit.
    ///
    /// # Errors
    ///
    /// [`TagRefused`], [`InvalidFieldValues`] or
    /// [`super::item_service::WriteDenied`], with nothing written; or a
    /// statement's failure.
    pub async fn create_tag(&self, new: NewTag, user: &UserContext) -> Result<TagItem> {
        Self::refuse_if_too_deep()?;
        let Some((category, tag_type)) = self.tag_category(&new.category_id).await? else {
            return Err(TagRefused::CategoryNotFound.into());
        };
        if !self
            .may_write_tags(&category, "create", new.owner_key.as_deref(), user)
            .await
        {
            return Err(TagRefused::Denied.into());
        }
        // A slug from the label is chosen under the category's lock, below.
        let slug = new.slug.filter(|s| !s.is_empty());
        let mut fields = fields_of(
            new.description.as_deref(),
            slug.as_deref(),
            new.weight.unwrap_or(0),
            &new.parent_ids,
        );
        put_extra_fields(&mut fields, &new.fields);
        if !new.fields.is_empty() {
            // A field of the type `user` may not edit is not theirs to set.
            let extra = Value::Object(new.fields.clone());
            self.gate_field_writes_for(user, &tag_type, Some(&extra), None, None)
                .await?;
        }
        let (refs, _, _, kind) = self
            .checked_file_references(
                &tag_type,
                None,
                Some(&mut fields),
                None,
                Titles {
                    input: &new.label,
                    stored: None,
                    status: Some(1),
                    stored_status: None,
                },
                LinkTargets::Now(Some(user)),
            )
            .await?;
        if kind.as_deref() != Some(TAG_KIND) {
            return Err(TagRefused::NoTagType.into());
        }
        self.authorize_new_file_references(None, &refs, user)
            .await?;
        let id = Uuid::now_v7();
        insert_tag_item(
            &self.inner.pool,
            id,
            &category.id,
            tag_type,
            new.label,
            fields,
            Some(&refs),
            true,
        )
        .await?;
        // The category service's tag lists read the tag items: every server's.
        crate::gather::category_service::bump_site();
        crate::gather::term_taps::item_inserted(&self.inner.pool, id).await;
        if let Some(tag) = self.tag(id).await? {
            return Ok(tag);
        }
        // Stored, and gone with its category before it was read.
        if !Category::exists(&self.inner.pool, &category.id).await? {
            return Err(TagRefused::CategoryNotFound.into());
        }
        anyhow::bail!("the tag was deleted as soon as it was made")
    }

    /// The tag item `id` on this request's site; `None` for anything else.
    /// It decides no access.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn tag(&self, id: Uuid) -> Result<Option<TagItem>> {
        let row: Option<TagRow> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {} FROM item i WHERE i.id = $1 AND i.kind = 2 \
             AND i.category_id IS NOT NULL AND i.tenant_id = $2",
            columns()
        )))
        .bind(id)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(&self.inner.pool)
        .await
        .context("failed to read a tag")?;
        Ok(row.map(tag_of))
    }

    /// Edit a tag: what `change` names, the rest as it is. `None` when there
    /// is no such tag. `user` needs the tag rule's update.
    ///
    /// The edit is built on the stored tag and written only while the tag is
    /// at the revision it was built on; one that another edit overtook is
    /// built again. Plugins hear of it through `tap_categories_term_update`,
    /// after the commit.
    ///
    /// # Errors
    ///
    /// [`TagRefused`], [`InvalidFieldValues`] or
    /// [`super::item_service::WriteDenied`], with nothing written; or a
    /// statement's failure.
    pub async fn update_tag(
        &self,
        id: Uuid,
        change: TagChange,
        user: &UserContext,
    ) -> Result<Option<TagItem>> {
        Self::refuse_if_too_deep()?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.update_tag_once(id, &change, user).await {
                Err(e)
                    if attempt < EDIT_ATTEMPTS
                        && e.downcast_ref::<crate::models::item::RevisionChanged>()
                            .is_some() =>
                {
                    continue;
                }
                Ok(Some(())) => {
                    // The category service's tag lists read the tag items: every server's.
                    crate::gather::category_service::bump_site();
                    crate::gather::term_taps::item_updated(&self.inner.pool, id).await;
                    return self.tag(id).await;
                }
                other => return other.map(|_| None),
            }
        }
    }

    /// One attempt of [`Self::update_tag`].
    async fn update_tag_once(
        &self,
        id: Uuid,
        change: &TagChange,
        user: &UserContext,
    ) -> Result<Option<()>> {
        let Some(item) = self.load(id).await?.filter(|i| i.kind == TAG_CODE) else {
            return Ok(None);
        };
        if self.tag(id).await?.is_none() {
            return Ok(None);
        }
        if item.stage_id != LIVE_STAGE_ID {
            return Err(super::kind::LiveOnly {
                kind: TAG_KIND.to_string(),
            }
            .into());
        }
        if !self
            .may_tag(&item, "update", change.owner_key.as_deref(), user)
            .await?
        {
            return Err(TagRefused::Denied.into());
        }
        let label = change.label.clone().unwrap_or_else(|| item.title.clone());
        // The fields its type added that `user` may not edit stay as stored,
        // as for every item: a change to one is refused.
        let gated;
        let change = match &change.fields {
            Some(extra) => {
                let mut proposed = item.fields.clone();
                put_extra_fields(&mut proposed, extra);
                // Decided with the groups holding the tag, as its form was.
                let block = self.field_access_block(item.id, user).await;
                let kept = self
                    .gate_field_writes_for(
                        user,
                        &item.item_type,
                        Some(&proposed),
                        Some(&item.fields),
                        block.as_ref(),
                    )
                    .await?
                    .unwrap_or(proposed);
                // What the gate kept of each field named: one it copied back
                // is written as stored, one removed stays removed.
                let named = extra
                    .keys()
                    .map(|name| (name.clone(), kept.get(name).cloned().unwrap_or(Value::Null)))
                    .collect();
                gated = TagChange {
                    fields: Some(named),
                    ..change.clone()
                };
                &gated
            }
            None => change,
        };
        // The change, made of whichever stored fields it is written over: the
        // ones read here, or the locked row's when another write came between.
        let edited = |stored: &Value| edited_fields(stored, change);
        self.write_tag_item(&item, label, edited, item.current_revision_id, user)
            .await?;
        Ok(Some(()))
    }

    /// Write the tag item `item` with `title` and the fields `edited` makes
    /// of the stored ones, judged as any edit, under its category's lock and
    /// while it is at revision `expected` (`RevisionChanged` otherwise).
    ///
    /// The fields are judged before the transaction, and again in it against
    /// the locked row, as every edit is: when another write changed the row
    /// meanwhile, `edited` builds on what it stored. `user` may attach no
    /// file they may not view.
    async fn write_tag_item(
        &self,
        item: &Item,
        title: String,
        edited: impl Fn(&Value) -> Value,
        expected: Option<Uuid>,
        user: &UserContext,
    ) -> Result<()> {
        let mut fields = edited(&item.fields);
        let (refs, check, _, _) = self
            .checked_file_references(
                &item.item_type,
                Some(item.id),
                Some(&mut fields),
                Some(&item.fields),
                Titles {
                    input: &title,
                    stored: Some(&item.title),
                    status: Some(1),
                    stored_status: Some(item.status),
                },
                LinkTargets::Now(Some(user)),
            )
            .await?;
        let had = super::file_refs::extract_file_references(&item.fields, check.definitions());
        self.authorize_new_file_references(Some((item.id, &had)), &refs, user)
            .await?;
        let found = edit_tag_item(
            &self.inner.pool,
            item,
            title,
            fields,
            edited,
            expected,
            Some(&refs),
            Some(&check),
        )
        .await?;
        if found {
            self.invalidate(item.id);
        }
        Ok(())
    }

    /// [`Self::update`] of a tag item: refused in a stage, else its title and
    /// fields written as a tag edit, at the revision `expected` when one is
    /// given ([`Self::update_expecting`]). The fields `user` may not edit are
    /// kept as stored, as for every item ([`Self::gate_field_writes_for`]).
    pub(super) async fn update_tag_item(
        &self,
        id: Uuid,
        input: UpdateItem,
        stage: Option<Uuid>,
        expected: Option<Uuid>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        Self::refuse_if_too_deep()?;
        if stage.is_some_and(|s| s != LIVE_STAGE_ID)
            || input.stage_id.is_some_and(|s| s != LIVE_STAGE_ID)
        {
            return Err(super::kind::LiveOnly {
                kind: TAG_KIND.to_string(),
            }
            .into());
        }
        let Some(item) = self.load(id).await? else {
            return Ok(None);
        };
        if !self.may_tag(&item, "update", None, user).await? {
            return Err(TagRefused::Denied.into());
        }
        // Decided with the groups holding the tag, as every item edit is.
        let block = self.field_access_block(item.id, user).await;
        let submitted = self
            .gate_field_writes_for(
                user,
                &item.item_type,
                input.fields.as_ref(),
                Some(&item.fields),
                block.as_ref(),
            )
            .await?;
        let title = input.title.unwrap_or_else(|| item.title.clone());
        let edited = |stored: &Value| submitted.clone().unwrap_or_else(|| stored.clone());
        // Only while the item is at the revision the caller expects, or at
        // the one read here.
        self.write_tag_item(
            &item,
            title,
            edited,
            expected.or(item.current_revision_id),
            user,
        )
        .await?;
        // The category service's tag lists read the tag items: every server's.
        crate::gather::category_service::bump_site();
        crate::gather::term_taps::item_updated(&self.inner.pool, id).await;
        self.load(id).await
    }

    /// Delete a tag item. Its children lose it as a parent and stay; an item
    /// whose field holds it keeps the value, as a tag of `category_tag`
    /// leaves them. `false` when there is no such tag. `user` needs the tag
    /// rule's delete.
    ///
    /// Plugins hear of it through `tap_categories_term_delete`, and of each
    /// child it leaves through `tap_categories_term_update`, after the
    /// commit.
    ///
    /// # Errors
    ///
    /// [`TagRefused::Denied`], with nothing deleted; or a statement's
    /// failure.
    pub async fn delete_tag(&self, id: Uuid, user: &UserContext) -> Result<bool> {
        self.delete_tag_through(id, None, user).await
    }

    /// [`Self::delete_tag`] for a writer that came by the owner route of the
    /// tag's category, whose key `owner_key` is ([`NewTag::owner_key`]).
    ///
    /// # Errors
    ///
    /// As [`Self::delete_tag`].
    pub async fn delete_tag_through(
        &self,
        id: Uuid,
        owner_key: Option<&str>,
        user: &UserContext,
    ) -> Result<bool> {
        Self::refuse_if_too_deep()?;
        let Some(item) = self.load(id).await?.filter(|i| i.kind == TAG_CODE) else {
            return Ok(false);
        };
        if !self.may_tag(&item, "delete", owner_key, user).await? {
            return Err(TagRefused::Denied.into());
        }
        let Some(gone) = delete_tag_items(&self.inner.pool, TagDelete::Tag(id)).await? else {
            return Ok(false);
        };
        self.invalidate(id);
        self.forget_translations(&gone.translations);
        for child in &gone.children {
            self.invalidate(*child);
        }
        gone.announce(&self.inner.pool).await;
        Ok(true)
    }

    /// The tag of `category` on this request's site whose slug is `slug`.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn tag_by_slug(&self, category: &str, slug: &str) -> Result<Option<TagItem>> {
        let row: Option<TagRow> = sqlx::query_as(AssertSqlSafe(by_slug_sql()))
            .bind(crate::tenant_scope::write_tenant())
            .bind(category)
            .bind(slug)
            .fetch_optional(&self.inner.pool)
            .await
            .context("failed to read a tag by its slug")?;
        Ok(row.map(tag_of))
    }

    /// A page of `category`'s tags on this request's site, in order by
    /// weight, label and id: the first `limit` (at most [`MAX_LIMIT`]) after
    /// `after`, with the cursor of the next page when this one is full.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn tags_in_order(
        &self,
        category: &str,
        after: Option<&TagCursor>,
        limit: usize,
    ) -> Result<TagPage> {
        let limit = limit.clamp(1, MAX_LIMIT);
        let sql = in_order_sql(after.is_some());
        let query = sqlx::query_as::<
            _,
            (
                Uuid,
                Option<String>,
                String,
                Option<String>,
                Option<String>,
                i16,
                Vec<Uuid>,
                i64,
                i64,
                String,
            ),
        >(AssertSqlSafe(sql))
        .bind(crate::tenant_scope::write_tenant())
        .bind(category)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX));
        let query = match after {
            Some(c) => query.bind(&c.weight).bind(&c.label).bind(c.id),
            None => query,
        };
        let rows = query
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to read a page of tags")?;
        let next = (rows.len() == limit)
            .then(|| rows.last())
            .flatten()
            .map(|r| TagCursor {
                weight: r.9.clone(),
                label: r.2.clone(),
                id: r.0,
            });
        let tags = rows
            .into_iter()
            .map(|r| tag_of((r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8)))
            .collect();
        Ok(TagPage { tags, next })
    }

    /// At most `limit` (up to [`MAX_LIMIT`]) tags of `category` on this
    /// request's site whose label starts with `prefix`, whatever its case, in
    /// the order of their lower cased label.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn tags_by_prefix(
        &self,
        category: &str,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<TagItem>> {
        tags_by_prefix_in(&self.inner.pool, category, prefix, limit).await
    }

    /// The children of tag `id` on this request's site, by weight, label and
    /// id.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn tag_children(&self, id: Uuid) -> Result<Vec<TagItem>> {
        let rows: Vec<TagRow> = sqlx::query_as(AssertSqlSafe(children_sql()))
            .bind(crate::tenant_scope::write_tenant())
            .bind(id)
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to read a tag's children")?;
        Ok(rows.into_iter().map(tag_of).collect())
    }

    /// Tag `id` and every tag below it on this request's site, each once, the
    /// tag first; none when there is no such tag.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn tag_and_descendant_ids(&self, id: Uuid) -> Result<Vec<Uuid>> {
        sqlx::query_scalar(AssertSqlSafe(descendants_sql()))
            .bind(crate::tenant_scope::write_tenant())
            .bind(id)
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to read a tag's descendants")
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely: a failure is the report.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parents_are_read_in_every_shape_and_a_bad_one_is_refused() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        assert!(parents_in(&json!({})).unwrap().is_empty());
        assert_eq!(
            parents_in(&json!({ "parent": [a.to_string(), { "target_id": b.to_string() }] }))
                .unwrap(),
            BTreeSet::from([a, b])
        );
        assert_eq!(
            parents_in(&json!({ "parent": a.to_string() })).unwrap(),
            BTreeSet::from([a])
        );
        let refused = parents_in(&json!({ "parent": ["x"] })).unwrap_err();
        assert_eq!(refused.0[0].code, PARENT_NOT_FOUND);
    }

    #[test]
    fn no_read_binds_its_kind_or_uses_an_offset() {
        for sql in [
            by_slug_sql(),
            in_order_sql(false),
            in_order_sql(true),
            by_prefix_sql(),
            children_sql(),
            descendants_sql(),
        ] {
            assert!(!sql.to_uppercase().contains("OFFSET"), "{sql}");
            assert!(!sql.to_lowercase().contains("count("), "{sql}");
            assert!(
                sql.contains("tenant_id = $1"),
                "every read keeps its site: {sql}"
            );
        }
    }

    #[test]
    fn a_tags_fields_hold_what_it_has() {
        let a = Uuid::from_u128(1);
        assert_eq!(
            fields_of(Some("d"), Some("s"), 3, &[a, a]),
            json!({ "weight": 3, "description": "d", "slug": "s", "parent": [a.to_string()] })
        );
        assert_eq!(fields_of(None, Some(""), 0, &[]), json!({ "weight": 0 }));
    }
}
