//! Menu links as the tests store and read them: rows of any site, menu and
//! stage, in a link's own words.
//!
//! A test that needs many links at once, or a link no screen makes, or reads
//! what a request stored, comes here rather than to the table they are kept
//! in.

use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

/// Removes every menu link of the site `$1`.
pub const REMOVE_OF_SITE: &str = "DELETE FROM menu_link WHERE tenant_id = $1";

/// A menu link with its site.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Link {
    /// Its id.
    pub id: Uuid,
    /// The site it is on.
    pub tenant_id: Uuid,
    /// The menu it is in.
    pub menu_name: String,
    /// Where it leads.
    pub path: String,
    /// Its text.
    pub title: String,
    /// The link it is under.
    pub parent_id: Option<Uuid>,
    /// Its place among its neighbours.
    pub weight: i32,
    /// Whether it is kept and not drawn.
    pub hidden: bool,
    /// The plugin that owns it.
    pub plugin: String,
    /// The stage it is on.
    pub stage_id: Uuid,
    /// When it was made.
    pub created: i64,
    /// When it was last changed.
    pub changed: i64,
}

impl Link {
    /// A shown Live link of the core at the top of `menu`, on the site `tenant`.
    pub fn new(tenant: Uuid, menu: &str, path: &str, title: &str) -> Self {
        Self {
            id: Uuid::now_v7(),
            tenant_id: tenant,
            menu_name: menu.to_string(),
            path: path.to_string(),
            title: title.to_string(),
            parent_id: None,
            weight: 0,
            hidden: false,
            plugin: "core".to_string(),
            stage_id: LIVE_STAGE_ID,
            created: 0,
            changed: 0,
        }
    }
}

/// Store `links`, in one statement. No cached menu is dropped.
///
/// # Panics
///
/// Panics when they cannot be stored.
pub async fn put(pool: &PgPool, links: &[Link]) {
    let column = |of: fn(&Link) -> String| links.iter().map(of).collect::<Vec<_>>();
    sqlx::query(
        "INSERT INTO menu_link (id, tenant_id, menu_name, path, title, parent_id, weight, \
                                hidden, plugin, stage_id, created, changed) \
         SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[], $5::text[], \
                              $6::uuid[], $7::int[], $8::bool[], $9::text[], $10::uuid[], \
                              $11::bigint[], $12::bigint[])",
    )
    .bind(links.iter().map(|l| l.id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.tenant_id).collect::<Vec<_>>())
    .bind(column(|l| l.menu_name.clone()))
    .bind(column(|l| l.path.clone()))
    .bind(column(|l| l.title.clone()))
    .bind(links.iter().map(|l| l.parent_id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.weight).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.hidden).collect::<Vec<_>>())
    .bind(column(|l| l.plugin.clone()))
    .bind(links.iter().map(|l| l.stage_id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.created).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.changed).collect::<Vec<_>>())
    .execute(pool)
    .await
    .expect("store the menu links");
}
