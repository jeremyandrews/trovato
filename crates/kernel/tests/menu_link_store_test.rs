// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the menu screens' model keeps now that a menu link is an item (BG15
//! part 20): one link for an address of a menu, a link that follows its page,
//! and the keys of a link that no other writer sets.
//!
//! Every test makes a site of its own on the `host` mode app and works in its
//! scope, so what it makes goes with the site.
//!
//! Requires Postgres and Redis.

mod common;

use common::own_site::{OwnSite, host_app, own_site};
use common::{defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::config_storage::{ConfigStorage, DirectConfigStorage};
use trovato_kernel::content::menu_link_kind::NewMenuLink;
use trovato_kernel::models::menu::Menu;
use trovato_kernel::models::menu_link::{CreateMenuLink, MenuLink};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::url_alias::{CreateUrlAlias, UrlAlias};
use trovato_kernel::models::{Item, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// A site of the test's own and its owner, who may change its menus.
struct Site {
    own: OwnSite,
    owner: Uuid,
}

async fn site(label: &str) -> Site {
    let own = own_site(label).await;
    let owner = sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
        .bind(own.tenant)
        .fetch_one(&host_app().db)
        .await
        .expect("the site's owner");
    Site { own, owner }
}

impl Site {
    fn editor(&self) -> UserContext {
        UserContext::authenticated(self.owner, vec!["administer site menus".to_string()])
    }

    /// A link of the menu `side` at `path`, under `parent`.
    async fn link(
        &self,
        path: &str,
        parent: Option<Uuid>,
        stage: Uuid,
    ) -> anyhow::Result<MenuLink> {
        self.own
            .within(MenuLink::create(
                &host_app().db,
                CreateMenuLink {
                    menu_name: Some("side".to_string()),
                    path: path.to_string(),
                    title: format!("Link to {path}"),
                    parent_id: parent,
                    weight: None,
                    hidden: None,
                    plugin: None,
                    stage_id: Some(stage),
                },
            ))
            .await
    }

    /// The link `id` as the screens read it.
    async fn read(&self, id: Uuid) -> Option<MenuLink> {
        self.own
            .within(MenuLink::find_by_id(&host_app().db, id))
            .await
            .expect("read a link")
    }

    /// The path the link `id` is drawn with.
    async fn path(&self, id: Uuid) -> String {
        self.read(id).await.expect("the link").path
    }

    /// A published page of the site with the Live address `alias`.
    async fn page(&self, alias: &str) -> (Uuid, Uuid) {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
             stage_id, language, item_group_id, tenant_id) \
             VALUES ($1, 'page', 'A page', $2, 1, 0, 0, '{}', $3, 'en', $1, $4)",
        )
        .bind(id)
        .bind(self.owner)
        .bind(LIVE_STAGE_ID)
        .bind(self.own.tenant)
        .execute(&host_app().db)
        .await
        .expect("store a page");
        (id, self.alias(id, alias).await)
    }

    /// Give the page `item` the Live address `alias`.
    async fn alias(&self, item: Uuid, alias: &str) -> Uuid {
        self.own
            .within(UrlAlias::create(
                &host_app().db,
                CreateUrlAlias {
                    source: format!("/item/{item}"),
                    alias: alias.to_string(),
                    language: None,
                    stage_id: None,
                },
            ))
            .await
            .expect("give the page an address")
            .id
    }

    async fn drop_alias(&self, id: Uuid) {
        self.own
            .within(UrlAlias::delete(&host_app().db, id))
            .await
            .expect("take the address away");
    }
}

/// The fields of the item a link is.
async fn fields_of(id: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1 AND kind = 7")
        .bind(id)
        .fetch_one(&host_app().db)
        .await
        .expect("the link's item")
}

/// Two saves of one address in one menu at once make one link: an index of the
/// `menu_link` table kept this, and the lock on the menu does now.
#[test]
fn one_address_written_twice_at_once_is_one_link() {
    run_test(async {
        let site = site("bg15u-race").await;
        let (page, _) = site.page("/raced").await;
        for path in ["/a-path", "/raced", &format!("/item/{page}")] {
            let (one, other) = tokio::join!(
                site.link(path, None, LIVE_STAGE_ID),
                site.link(path, None, LIVE_STAGE_ID)
            );
            assert!(
                one.is_ok() != other.is_ok(),
                "{path}: one of the two is stored: {one:?} {other:?}"
            );
            let refusal = one.err().or(other.err()).unwrap();
            assert!(
                format!("{refusal:#}").contains("already in this menu"),
                "{path}: {refusal:#}"
            );
        }
    });
}

/// A link to a page is drawn as it was written while that leads to a page, and
/// else with the address of the page it led to last, or as its system path.
#[test]
fn a_link_follows_its_page() {
    run_test(async {
        let site = site("bg15u-follow").await;
        let (page, first) = site.page("/about").await;
        let link = site.link("/about", None, LIVE_STAGE_ID).await.unwrap().id;
        assert_eq!(site.path(link).await, "/about");

        // Another address beside it changes nothing.
        let second = site.alias(page, "/about-us").await;
        assert_eq!(site.path(link).await, "/about");
        site.drop_alias(first).await;
        assert_eq!(site.path(link).await, "/about-us");

        // A page that takes the old address takes the link: `menu_link_address_test`
        // has every way it can.
        let (other, taken) = site.page("/about").await;
        assert_eq!(site.path(link).await, "/about");
        let twice = site.link("/about", None, LIVE_STAGE_ID).await;
        assert!(twice.is_err(), "the menu has a link with this address");
        // Gone, the link follows that page, the one it led to last.
        site.drop_alias(taken).await;
        assert_eq!(site.path(link).await, format!("/item/{other}"));
        site.drop_alias(second).await;
        assert_eq!(site.path(link).await, format!("/item/{other}"));
        site.alias(other, "/back").await;
        assert_eq!(site.path(link).await, "/back");
    });
}

/// `_path`, `_under` and `_plugin` are the store's: a write of the item through
/// `ItemService` neither sets nor clears one, and giving the link another page
/// drops how it was written.
#[test]
fn no_other_writer_sets_the_stores_own_keys() {
    run_test(async {
        let site = site("bg15u-keys").await;
        let app = host_app();
        let editor = site.editor();
        site.own
            .within(async { Menu::named("side", "Side").insert(&app.db).await })
            .await
            .expect("make a menu");
        let forged =
            json!({ "_plugin": "trovato_blog", "_path": "/forged", "_under": Uuid::now_v7() });
        let merged = |of: &Value| {
            let mut fields = of.clone();
            for (key, value) in forged.as_object().unwrap() {
                fields[key] = value.clone();
            }
            fields
        };
        let change = |fields: Value| UpdateItem {
            fields: Some(fields),
            ..serde_json::from_value(json!({})).unwrap()
        };

        let made: Item = site
            .own
            .within(app.state.items().create_menu_link(
                NewMenuLink::new("side", "Plain", json!({ "uri": "/plain" })),
                &editor,
            ))
            .await
            .expect("a link");
        site.own
            .within(
                app.state
                    .items()
                    .update(made.id, change(merged(&made.fields)), &editor),
            )
            .await
            .ok();
        let stored = fields_of(made.id).await;
        for key in ["_plugin", "_path", "_under"] {
            assert_eq!(stored.get(key), None, "{key} was forged: {stored}");
        }
        assert_eq!(site.read(made.id).await.unwrap().plugin, "core");

        // And what is stored stays when a writer leaves it out.
        let (page, _) = site.page("/kept").await;
        let link = site.link("/kept", None, LIVE_STAGE_ID).await.unwrap().id;
        sqlx::query(
            "UPDATE item SET fields = fields || '{\"_plugin\": \"trovato_blog\"}' WHERE id = $1",
        )
        .bind(link)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.items().invalidate(link);
        let bare = json!({ "link": { "target_item": page }, "weight": 7 });
        site.own
            .within(app.state.items().update(link, change(bare), &editor))
            .await
            .expect("change a link as an item");
        let stored = fields_of(link).await;
        assert_eq!(stored["weight"], json!(7), "{stored}");
        assert_eq!(stored["_path"], json!("/kept"), "{stored}");
        assert_eq!(stored["_plugin"], json!("trovato_blog"), "{stored}");

        let away = json!({ "link": { "uri": "/elsewhere" }, "weight": 7 });
        site.own
            .within(app.state.items().update(link, change(away), &editor))
            .await
            .expect("lead it elsewhere");
        assert_eq!(fields_of(link).await.get("_path"), None);
        assert_eq!(site.path(link).await, "/elsewhere");
    });
}

/// A config delete of a link reaches the links of its own site alone, and those
/// under the link go to the one it was under: a foreign key put them at the top.
#[test]
fn a_config_delete_lifts_the_links_under_it() {
    run_test(async {
        let site_a = site("bg15u-del-a").await;
        let site_b = site("bg15u-del-b").await;
        let storage = DirectConfigStorage::new(host_app().db.clone());
        let top = site_a.link("/top", None, LIVE_STAGE_ID).await.unwrap().id;
        let middle = site_a
            .link("/middle", Some(top), LIVE_STAGE_ID)
            .await
            .unwrap()
            .id;
        let low = site_a
            .link("/low", Some(middle), LIVE_STAGE_ID)
            .await
            .unwrap()
            .id;
        let id = middle.to_string();
        let gone = site_b.own.within(storage.delete("menu_link", &id)).await;
        assert!(!gone.unwrap_or(false), "another site's link is not deleted");
        assert!(site_a.read(middle).await.is_some());
        assert!(
            site_a
                .own
                .within(storage.delete("menu_link", &id))
                .await
                .expect("delete a link")
        );
        assert!(site_a.read(middle).await.is_none());
        assert_eq!(site_a.read(low).await.unwrap().parent_id, Some(top));
    });
}

/// A page moved to a stage takes its links along, and the move is refused when
/// the menu has a link with that address there: it is never stored twice.
#[test]
fn a_move_to_a_stage_keeps_one_link_for_an_address() {
    run_test(async {
        let site = site("bg15u-stage").await;
        let app = host_app();
        let stage = site
            .own
            .within(common::create_test_stage(app, "bg15u"))
            .await;
        let (page, _) = site.page("/staged-page").await;
        let path = format!("/item/{page}");
        let live = site.link(&path, None, LIVE_STAGE_ID).await.unwrap().id;
        let staged = site.link(&path, None, stage).await.unwrap().id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(vec![live, staged])
                .execute(&pool)
                .await
                .expect("remove the links");
        });
        let moved = |to: Uuid, from: Uuid| async move {
            let mut tx = app.db.begin().await.unwrap();
            let moved = trovato_kernel::stage::move_dependents(&mut tx, from, to, Some(page)).await;
            if moved.is_ok() {
                tx.commit().await.unwrap();
            }
            moved
        };
        let refused = site.own.within(moved(stage, LIVE_STAGE_ID)).await;
        assert!(
            format!("{:#}", refused.expect_err("the stage has the link"))
                .contains("already in this menu")
        );
        assert_eq!(site.read(live).await.unwrap().stage_id, LIVE_STAGE_ID);
        site.own
            .within(MenuLink::delete(&app.db, staged))
            .await
            .unwrap();
        site.own
            .within(moved(stage, LIVE_STAGE_ID))
            .await
            .expect("the address is free there");
        assert_eq!(site.read(live).await.unwrap().stage_id, stage);
    });
}
