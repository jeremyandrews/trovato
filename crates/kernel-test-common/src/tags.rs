//! Tags as a test seeds them (BG11 part 13): tag items in a category, written
//! with SQL as a tag write leaves them, for a test that needs a tag of a
//! given id, date or site without going through the category service. A tag
//! with parents, or one a test then edits, is better made through
//! `CategoryService::create_tag`, which judges them.

use sqlx::PgPool;
use uuid::Uuid;

/// A tag to seed. Every value but the id, the category and the label is the
/// default a tag write gives.
#[derive(Debug, Clone)]
pub struct SeedTag<'a> {
    /// Its id.
    pub id: Uuid,
    /// Its category.
    pub category: &'a str,
    /// Its label, the item's title.
    pub label: &'a str,
    /// Its description, none by default.
    pub description: Option<&'a str>,
    /// Its slug, none by default.
    pub slug: Option<&'a str>,
    /// Its weight.
    pub weight: i16,
    /// When it was made and last changed, unix seconds.
    pub created: i64,
    /// Its site, the network's by default.
    pub tenant: Uuid,
}

impl<'a> SeedTag<'a> {
    /// A tag `label` of `category` with the id `id`, on the network.
    pub fn new(id: Uuid, category: &'a str, label: &'a str) -> Self {
        Self {
            id,
            category,
            label,
            description: None,
            slug: None,
            weight: 0,
            created: 0,
            tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        }
    }
}

/// Insert `tag` as a tag item of type `tag`, Live and published, with its one
/// revision, as a root. A test that seeds the same id twice keeps the first.
///
/// # Panics
///
/// When the statement fails.
pub async fn insert_tag(pool: &PgPool, tag: SeedTag<'_>) {
    let mut fields = serde_json::json!({ "weight": tag.weight });
    if let Some(description) = tag.description {
        fields["description"] = serde_json::json!(description);
    }
    if let Some(slug) = tag.slug {
        fields["slug"] = serde_json::json!(slug);
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(tag.id)
        .fetch_one(pool)
        .await
        .expect("look for the tag");
    if exists {
        return;
    }
    // The two foreign keys between the rows are checked at the end of the
    // statement, when both exist.
    sqlx::query(
        "WITH revision AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                      log, tenant_id) \
           VALUES ($7, $1, '00000000-0000-0000-0000-000000000000', $2, 1, $4, $3, \
                   'Initial revision', $5)) \
         INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                           changed, promote, sticky, fields, language, item_group_id, tenant_id, \
                           category_id) \
         VALUES ($1, $7, 'tag', $2, '00000000-0000-0000-0000-000000000000', 1, $3, $3, 0, 0, \
                 $4, 'en', $1, $5, $6)",
    )
    .bind(tag.id)
    .bind(tag.label)
    .bind(tag.created)
    .bind(&fields)
    .bind(tag.tenant)
    .bind(tag.category)
    .bind(Uuid::now_v7())
    .execute(pool)
    .await
    .expect("seed a tag item");
}
