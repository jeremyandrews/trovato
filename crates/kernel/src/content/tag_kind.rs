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
use crate::models::{Category, CreateItem, Item, UpdateItem};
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

/// How many numbered slugs past the label's own a new tag tries.
const SLUG_TRIES: usize = 100;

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
    /// The weight as the order reads it, which an import may have stored
    /// with a fraction.
    pub weight: f64,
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
}

impl std::fmt::Display for TagRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::CategoryNotFound => "Category not found",
            Self::Denied => "access denied",
            Self::NoCategory => "A tag is made in a category",
            Self::NoTagType => "This category's tag type is not a tag type",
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
        format!(" AND ({WEIGHT_SQL}, i.title, i.id) > ($4::numeric, $5::text, $6::uuid)")
    } else {
        String::new()
    };
    format!(
        "SELECT {}, {WEIGHT_SQL}::float8 FROM item i \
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

/// Lock the category of the tag item `id` (`FOR NO KEY UPDATE`) and read its
/// `hierarchy`, with the tag's category and site. `None` when the row has no
/// category, or one its site does not see.
async fn lock_category_of(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<(String, Uuid, i16)>> {
    sqlx::query_as(
        "SELECT c.id, i.tenant_id, c.hierarchy FROM item i \
         JOIN category c ON c.id = i.category_id \
              AND (c.tenant_id = i.tenant_id OR c.tenant_id = $2) \
         WHERE i.id = $1 FOR NO KEY UPDATE OF c",
    )
    .bind(id)
    .bind(DEFAULT_TENANT_ID)
    .fetch_optional(conn)
    .await
    .context("failed to lock the tag's category")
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
                                     WHERE e.tag_id = up.id)) FROM up \
             ) SELECT EXISTS (SELECT 1 FROM up WHERE id = $2)",
        )
        .bind(&ids)
        .bind(new.id)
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
/// still name, whatever shape it held them in.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn forget_parent(conn: &mut PgConnection, children: &[Uuid]) -> Result<()> {
    sqlx::query(
        "UPDATE item c SET fields = CASE \
             WHEN EXISTS (SELECT 1 FROM item_tag_parent e WHERE e.tag_id = c.id) \
             THEN jsonb_set(c.fields, '{parent}', \
                  (SELECT jsonb_agg(e.parent_id::text ORDER BY e.parent_id) \
                   FROM item_tag_parent e WHERE e.tag_id = c.id)) \
             ELSE c.fields - 'parent' END \
         WHERE c.id = ANY($1) AND c.kind = 2",
    )
    .bind(children)
    .execute(conn)
    .await
    .context("failed to drop a deleted tag from its children's parents")?;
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
        "WITH gone AS (DELETE FROM item_tag_parent WHERE tag_id = $1 AND NOT parent_id = ANY($2)) \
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

/// Lock category `id`, the first statement of a tag write. `FOR NO KEY
/// UPDATE`, which two tag writes of one category cannot both hold, and which
/// lets a row that names the category (a tag of `category_tag`) be written
/// meanwhile.
async fn lock_category(conn: &mut PgConnection, id: &str) -> Result<()> {
    sqlx::query("SELECT 1 FROM category WHERE id = $1 FOR NO KEY UPDATE")
        .bind(id)
        .execute(conn)
        .await
        .context("failed to lock the category")?;
    Ok(())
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
        let tag_type: String = sqlx::query_scalar("SELECT tag_type FROM category WHERE id = $1")
            .bind(id)
            .fetch_one(&self.inner.pool)
            .await
            .context("failed to read the category's tag type")?;
        Ok(Some((category, tag_type)))
    }

    /// Whether `user` may do `operation` on the tags of `category`, by the tag
    /// rule ([`crate::access::tag`]): the create check, which has no item.
    pub async fn may_write_tags(
        &self,
        category: &Category,
        operation: &str,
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
            },
            stage: crate::access::StageFacts::live(),
            groups: crate::access::GroupAccessFacts::none(),
            plugins: Vec::new(),
        };
        if crate::access::decide::step_bypass(&facts).is_none() {
            self.owner_facts(category, user, &mut facts).await;
        }
        crate::access::decide_item_access(&facts).allowed
    }

    /// What the tag rule reads of a tag's category beside the item: whether a
    /// plugin's owner owns it, whether the viewer holds the owner's declared
    /// permission, and the owner plugin's answer for the operation (a `view`
    /// asks `view`, anything else `administer terms`).
    pub(super) async fn owner_facts(
        &self,
        category: &Category,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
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
        let operation = if view {
            owned::VIEW
        } else {
            owned::ADMINISTER_TERMS
        };
        let answer = owned::ask_owner(
            &self.inner.dispatcher,
            self.tap_state(user),
            owner,
            owner_id,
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
    /// category's owner facts ([`Self::owner_facts`]).
    pub(super) async fn tag_access_facts(
        &self,
        item: &Item,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
    ) -> Result<()> {
        let category: Option<String> =
            sqlx::query_scalar("SELECT category_id FROM item WHERE id = $1")
                .bind(item.id)
                .fetch_optional(&self.inner.pool)
                .await
                .context("failed to read a tag's category")?
                .flatten();
        let category = match category {
            Some(id) => Category::find_by_id(&self.inner.pool, &id).await?,
            None => None,
        };
        match category {
            Some(category) => self.owner_facts(&category, user, facts).await,
            // A tag whose category its site does not see is closed: as an
            // owned one with no answer and no permission.
            None => facts.item.tag_owned = true,
        }
        Ok(())
    }

    /// A slug for `label` that no tag of `category` on this site has: the
    /// label's own, else the first free of `label-1` to `label-100`; `None`
    /// when the label slugifies to nothing or every one is taken. Read on
    /// `conn` under the category's lock, so two tags made at once never pick
    /// one slug.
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
        let candidates: Vec<String> = std::iter::once(base.clone())
            .chain((1..=SLUG_TRIES).map(|n| format!("{base}-{n}")))
            .collect();
        let free: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT s FROM unnest($3::text[]) WITH ORDINALITY AS c(s, n) \
             WHERE NOT EXISTS (SELECT 1 FROM item i WHERE i.category_id = $2 \
                               AND i.tenant_id = $1 AND {SLUG_SQL} = c.s) \
             ORDER BY n LIMIT 1"
        )))
        .bind(crate::tenant_scope::write_tenant())
        .bind(category)
        .bind(&candidates)
        .fetch_optional(conn)
        .await
        .context("failed to find a free slug")?;
        Ok(free)
    }

    /// Make a tag item in `new.category_id`, with its parents, in one
    /// transaction.
    ///
    /// `user` needs the tag rule's create ([`Self::may_write_tags`]). The
    /// values are judged by the `tag` type's field checks, the parents by the
    /// rules in [the module docs](self), the slug by its unique index.
    /// Plugins hear of it through `tap_categories_term_insert`, after the
    /// commit.
    ///
    /// # Errors
    ///
    /// [`TagRefused`] or [`InvalidFieldValues`], with nothing written; or a
    /// statement's failure.
    pub async fn create_tag(&self, new: NewTag, user: &UserContext) -> Result<TagItem> {
        Self::refuse_if_too_deep()?;
        let Some((category, tag_type)) = self.tag_category(&new.category_id).await? else {
            return Err(TagRefused::CategoryNotFound.into());
        };
        if !self.may_write_tags(&category, "create", user).await {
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
        let (refs, _, _, kind) = self
            .checked_file_references(
                &tag_type,
                Some(&mut fields),
                None,
                Titles {
                    input: &new.label,
                    stored: None,
                    status: Some(1),
                    stored_status: None,
                },
                LinkTargets::Now,
            )
            .await?;
        if kind.as_deref() != Some(TAG_KIND) {
            return Err(TagRefused::NoTagType.into());
        }
        let id = Uuid::now_v7();
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a tag")?;
        lock_category(&mut tx, &category.id).await?;
        if slug.is_none()
            && let Some(free) = Self::free_tag_slug(&mut tx, &category.id, &new.label).await?
        {
            fields[SLUG] = json!(free);
        }
        let input = CreateItem {
            item_type: tag_type,
            title: new.label,
            // A tag has no author, as a tag of `category_tag` has none: the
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
            Some(&refs),
            None,
            None,
            None,
            None,
            None,
            Some(crate::models::item::Place::Category(&category.id)),
        )
        .await
        .map_err(slug_refusal)?;
        tx.commit()
            .await
            .map_err(|e| slug_refusal(anyhow::Error::from(e)))
            .context("failed to commit a tag")?;
        crate::gather::term_taps::item_inserted(&self.inner.pool, id).await;
        self.tag(id).await?.context("the tag just made is gone")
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
    /// [`TagRefused`] or [`InvalidFieldValues`], with nothing written; or a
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
        let Some(stored) = self.tag(id).await? else {
            return Ok(None);
        };
        if item.stage_id != LIVE_STAGE_ID {
            return Err(super::kind::LiveOnly {
                kind: TAG_KIND.to_string(),
            }
            .into());
        }
        if !self.check_access(&item, "update", user).await? {
            return Err(TagRefused::Denied.into());
        }
        let label = change.label.clone().unwrap_or_else(|| stored.label.clone());
        let description = change.description.clone().or(stored.description.clone());
        let slug = match &change.slug {
            Some(s) if s.is_empty() => None,
            Some(s) => Some(s.clone()),
            None => stored.slug.clone(),
        };
        let weight = change.weight.unwrap_or(stored.weight);
        let parents = change
            .parent_ids
            .clone()
            .unwrap_or_else(|| stored.parent_ids.clone());
        // The tag's other fields (of a site's own tag type) stay as stored.
        let mut fields = item.fields.clone();
        if let Some(map) = fields.as_object_mut() {
            for name in [DESCRIPTION, SLUG, PARENT] {
                map.remove(name);
            }
        }
        if let (Some(map), Value::Object(values)) = (
            fields.as_object_mut(),
            fields_of(description.as_deref(), slug.as_deref(), weight, &parents),
        ) {
            map.extend(values);
        }
        // Parents the change does not name are the ones stored when it
        // writes, read under the category's lock: a parent deleted meanwhile
        // is not written back.
        let keep = change.parent_ids.is_none();
        self.write_tag_item(&item, label, fields, item.current_revision_id, keep)
            .await?;
        Ok(Some(()))
    }

    /// Write the tag item `item` with `title` and `fields`, judged as any
    /// edit, under its category's lock and while it is at revision `expected`
    /// (`RevisionChanged` otherwise). With `keep_parents`, the `parent` field
    /// written is the tag's parents as stored once the lock is held.
    async fn write_tag_item(
        &self,
        item: &Item,
        title: String,
        mut fields: Value,
        expected: Option<Uuid>,
        keep_parents: bool,
    ) -> Result<()> {
        let (refs, _, _, _) = self
            .checked_file_references(
                &item.item_type,
                Some(&mut fields),
                Some(&item.fields),
                Titles {
                    input: &title,
                    stored: Some(&item.title),
                    status: Some(1),
                    stored_status: Some(item.status),
                },
                LinkTargets::Now,
            )
            .await?;
        let category: Option<String> =
            sqlx::query_scalar("SELECT category_id FROM item WHERE id = $1")
                .bind(item.id)
                .fetch_optional(&self.inner.pool)
                .await
                .context("failed to read a tag's category")?
                .flatten();
        let Some(category) = category else {
            return Err(TagRefused::NoCategory.into());
        };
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
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a tag edit")?;
        lock_category(&mut tx, &category).await?;
        let mut input = input;
        if keep_parents {
            let held: Vec<Uuid> = sqlx::query_scalar(
                "SELECT parent_id FROM item_tag_parent WHERE tag_id = $1 ORDER BY parent_id",
            )
            .bind(item.id)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read a tag's parents")?;
            if let Some(map) = input.fields.as_mut().and_then(Value::as_object_mut) {
                if held.is_empty() {
                    map.remove(PARENT);
                } else {
                    let ids: Vec<String> = held.iter().map(Uuid::to_string).collect();
                    map.insert(PARENT.to_string(), json!(ids));
                }
            }
        }
        let found = Item::update_in(
            &mut tx,
            item.id,
            Uuid::nil(),
            input,
            Some(&refs),
            None,
            None,
            None,
            None,
            expected,
        )
        .await
        .map_err(slug_refusal)?;
        if !found {
            return Ok(());
        }
        tx.commit()
            .await
            .map_err(|e| slug_refusal(anyhow::Error::from(e)))
            .context("failed to commit a tag edit")?;
        self.invalidate(item.id);
        Ok(())
    }

    /// [`Self::update`] of a tag item: refused in a stage, else its title and
    /// fields written as a tag edit, at the revision `expected` when one is
    /// given ([`Self::update_expecting`]).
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
        if !self.check_access(&item, "update", user).await? {
            return Err(TagRefused::Denied.into());
        }
        let title = input.title.unwrap_or_else(|| item.title.clone());
        let keep = input.fields.is_none();
        let fields = input.fields.unwrap_or_else(|| item.fields.clone());
        // Only while the item is at the revision the caller expects, or at
        // the one read here.
        self.write_tag_item(
            &item,
            title,
            fields,
            expected.or(item.current_revision_id),
            keep,
        )
        .await?;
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
        Self::refuse_if_too_deep()?;
        let Some(item) = self.load(id).await?.filter(|i| i.kind == TAG_CODE) else {
            return Ok(false);
        };
        if !self.check_access(&item, "delete", user).await? {
            return Err(TagRefused::Denied.into());
        }
        let category: Option<String> =
            sqlx::query_scalar("SELECT category_id FROM item WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.inner.pool)
                .await
                .context("failed to read a tag's category")?
                .flatten();
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a tag delete")?;
        if let Some(category) = &category {
            lock_category(&mut tx, category).await?;
        }
        // Under the category's lock no child is added or removed meanwhile.
        let children: Vec<Uuid> =
            sqlx::query_scalar("SELECT tag_id FROM item_tag_parent WHERE parent_id = $1")
                .bind(id)
                .fetch_all(&mut *tx)
                .await
                .context("failed to read a tag's children")?;
        let deleted = Item::delete_in(&mut tx, id).await?;
        if !deleted {
            return Ok(false);
        }
        tx.commit().await.context("failed to commit a tag delete")?;
        crate::menu::invalidate_config_menus();
        self.invalidate(id);
        crate::gather::term_taps::deleted(id).await;
        for child in children {
            self.invalidate(child);
            crate::gather::term_taps::item_updated(&self.inner.pool, child).await;
        }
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
                f64,
            ),
        >(AssertSqlSafe(sql))
        .bind(crate::tenant_scope::write_tenant())
        .bind(category)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX));
        let query = match after {
            Some(c) => query.bind(c.weight).bind(&c.label).bind(c.id),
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
                weight: r.9,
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
        let limit = limit.clamp(1, MAX_LIMIT);
        let rows: Vec<TagRow> = sqlx::query_as(AssertSqlSafe(by_prefix_sql()))
            .bind(crate::tenant_scope::write_tenant())
            .bind(category)
            .bind(prefix.to_lowercase())
            .bind(i64::try_from(limit).unwrap_or(i64::MAX))
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to read tags by prefix")?;
        Ok(rows.into_iter().map(tag_of).collect())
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
