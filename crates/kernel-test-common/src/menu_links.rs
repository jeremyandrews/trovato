//! Menu links as the tests store and read them: rows of any site, menu and
//! stage, in a link's own words.
//!
//! A test that needs many links at once, or a link no screen makes, or reads
//! what a request stored, comes here rather than to the table they are kept
//! in.

use std::collections::BTreeSet;

use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

/// Removes every menu link of the site `$1`.
pub const REMOVE_OF_SITE: &str = "DELETE FROM item WHERE tenant_id = $1 AND kind = 7";

/// The menu links as rows, to select from under a name of the statement's own:
/// the columns of [`Link`], with `written_path`, the address a link was written
/// with (`path` is the one it is drawn with), and `target_id`, the item it leads
/// to.
pub use trovato_kernel::models::menu_link_store::LINK_ROWS as ROWS;

/// `sql` over the menu links: each `{links}` in it is their rows ([`ROWS`]), to
/// be given a name, as in `SELECT path FROM {links} l WHERE l.id = $1`. For a
/// statement that reads.
pub fn sql(sql: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(sql.replace("{links}", ROWS))
}

/// Hang the link `id` under `parent`, a link of the same menu, or at the top, as
/// a write past every rule of the kernel would: no revision, no menu locked.
///
/// # Errors
///
/// The refusal of the database.
pub async fn hang<'e>(
    db: impl sqlx::PgExecutor<'e>,
    id: Uuid,
    parent: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE item SET fields = (fields - 'parent') || \
             jsonb_strip_nulls(jsonb_build_object('parent', $2::uuid)) \
         WHERE id = $1 AND kind = 7",
    )
    .bind(id)
    .bind(parent)
    .execute(db)
    .await
    .map(|_| ())
}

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

/// Store `links`, each with its first revision and its references, its menu made
/// when the site has none of that name. No cached menu is dropped. A parent may
/// be stored already, or be another of `links`.
///
/// # Panics
///
/// Panics when they cannot be stored.
pub async fn put(pool: &PgPool, links: &[Link]) {
    try_put(pool, links).await.expect("store the menu links");
}

/// [`put`], for a test of what is refused.
///
/// # Errors
///
/// The refusal of the database; nothing is stored then.
pub async fn try_put(pool: &PgPool, links: &[Link]) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let menus: BTreeSet<(Uuid, &str)> = links
        .iter()
        .map(|l| (l.tenant_id, l.menu_name.as_str()))
        .collect();
    for (site, menu) in menus {
        sqlx::query("SELECT keep_menu($1, $2)")
            .bind(site)
            .bind(menu)
            .execute(&mut *tx)
            .await?;
    }
    let column = |of: fn(&Link) -> String| links.iter().map(of).collect::<Vec<_>>();
    // A parent of another menu is kept beside the link, as an import keeps one.
    sqlx::query(
        "WITH given AS ( \
             SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[], $5::text[], \
                                  $6::uuid[], $7::int[], $8::bool[], $9::text[], $10::uuid[], \
                                  $11::bigint[], $12::bigint[]) \
                  AS g (id, tenant_id, menu_name, path, title, parent_id, weight, hidden, \
                        plugin, stage_id, created, changed)), \
         led AS ( \
             SELECT g.*, menu_link_target(g.tenant_id, g.path) AS target, \
                    COALESCE((SELECT p.menu_name FROM given p WHERE p.id = g.parent_id), \
                             (SELECT i.menu_name FROM item i WHERE i.id = g.parent_id)) AS above \
             FROM given g), \
         made AS ( \
             INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language, item_group_id, tenant_id, menu_name) \
             SELECT id, 'menu_link', title, $13, CASE WHEN hidden THEN 0 ELSE 1 END, created, \
                    changed, \
                    jsonb_strip_nulls(jsonb_build_object( \
                        'link', CASE WHEN target IS NULL THEN jsonb_build_object('uri', path) \
                                     ELSE jsonb_build_object('target_item', target) END, \
                        '_path', CASE WHEN target IS NOT NULL THEN path END, \
                        'weight', weight, \
                        'parent', CASE WHEN above = menu_name THEN parent_id END, \
                        '_under', CASE WHEN above <> menu_name THEN parent_id END, \
                        '_plugin', NULLIF(plugin, 'core'))), \
                    stage_id, 'en', id, tenant_id, menu_name \
             FROM led RETURNING id) \
         SELECT count(*) FROM made",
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
    .bind(Uuid::nil())
    .execute(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = links.iter().map(|l| l.id).collect();
    sqlx::query(
        "WITH made AS ( \
             INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        tenant_id) \
             SELECT gen_random_uuid(), id, author_id, title, status, fields, created, tenant_id \
             FROM item WHERE id = ANY($1) RETURNING id, item_id) \
         UPDATE item i SET current_revision_id = made.id FROM made WHERE i.id = made.item_id",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT t.id, l.id, held.field, l.stage_id, l.stage_id = $2 AND l.status = 1, l.tenant_id \
         FROM item l CROSS JOIN LATERAL \
              (VALUES ('link', l.fields->'link'->>'target_item'), ('parent', l.fields->>'parent')) \
              AS held (field, target) \
         JOIN item t ON t.id = held.target::uuid AND t.tenant_id = l.tenant_id \
         WHERE l.id = ANY($1)",
    )
    .bind(&ids)
    .bind(LIVE_STAGE_ID)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}
