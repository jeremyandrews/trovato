// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the other writers of a menu link leave behind them, now that a link is an
//! item (BG15 part 20): its translations go to its stage with it, a server that
//! has read it reads it no more once it is deleted, and its language keeps no
//! language from being deleted.
//!
//! Every test makes a site of its own on the `host` mode app and works in its
//! scope, so what it makes goes with the site.
//!
//! Requires Postgres and Redis.

mod common;

use common::own_site::{OwnSite, host_app, own_site};
use common::run_test;
use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage, DirectConfigStorage};
use trovato_kernel::content::item_alias::AliasWrite;
use trovato_kernel::models::language::{CreateLanguage, Language};
use trovato_kernel::models::menu_link::{CreateMenuLink, MenuLink};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

/// A link of the menu `side` of `site` at `path`.
async fn link(site: &OwnSite, path: &str) -> MenuLink {
    site.within(MenuLink::create(
        &host_app().db,
        CreateMenuLink {
            menu_name: Some("side".to_string()),
            path: path.to_string(),
            title: format!("Link to {path}"),
            parent_id: None,
            weight: None,
            hidden: None,
            plugin: None,
            stage_id: None,
        },
    ))
    .await
    .expect("make a link")
}

/// An import that puts a link on another stage puts its translations there too: a
/// translation is on the stage of what it translates.
#[test]
fn an_import_takes_a_links_translations_to_its_stage() {
    run_test(async {
        let site = own_site("bg15u-imp-stage").await;
        let app = host_app();
        let stage = site.within(common::create_test_stage(app, "bg15u")).await;
        let mut link = link(&site, "/translated").await;
        sqlx::query("SELECT translation_into_item($1, 'it', 'Titolo', '{}', 0, 0, false, 0)")
            .bind(link.id)
            .execute(&app.db)
            .await
            .expect("translate the link");
        let storage = DirectConfigStorage::new(app.db.clone());
        for to in [stage, LIVE_STAGE_ID] {
            link.stage_id = to;
            site.within(storage.save(&ConfigEntity::MenuLink(link.clone())))
                .await
                .expect("import the link");
            let stages: Vec<(i16, Uuid)> = sqlx::query_as(
                "SELECT kind, stage_id FROM item WHERE id = $1 OR host_id = $1 ORDER BY kind",
            )
            .bind(link.id)
            .fetch_all(&app.db)
            .await
            .unwrap();
            assert_eq!(stages, [(7, to), (8, to)]);
        }
    });
}

/// A link deleted on the menu screens is gone for a server that had read its item.
#[test]
fn a_deleted_link_is_no_longer_in_the_item_cache() {
    run_test(async {
        // This app listens to what the servers tell each other; the `host` mode one
        // does not.
        let app = common::shared_app().await;
        let site = trovato_kernel::tenant_scope::Scope {
            tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
            network_host: false,
        };
        let menu = format!("m{}", Uuid::now_v7().simple());
        common::defer_menu_cleanup(&app.db, &menu);
        let link = trovato_kernel::tenant_scope::scope(
            site,
            app.state.menu_links().create(CreateMenuLink {
                menu_name: Some(menu),
                path: "/cached".to_string(),
                title: "Cached".to_string(),
                parent_id: None,
                weight: None,
                hidden: None,
                plugin: None,
                stage_id: None,
            }),
        )
        .await
        .expect("make a link");
        let read = || async {
            trovato_kernel::tenant_scope::scope(site, app.state.items().load(link.id))
                .await
                .expect("read the link's item")
        };
        let told =
            || trovato_kernel::cache::generation::settled(std::time::Duration::from_secs(20));
        assert!(told().await, "the servers are told of the link");
        assert!(read().await.is_some());
        assert!(
            trovato_kernel::tenant_scope::scope(site, app.state.menu_links().delete(link.id))
                .await
                .expect("delete the link")
        );
        assert!(told().await, "the servers are told of the delete");
        assert!(read().await.is_none(), "the deleted link is still read");
    });
}

/// A link that leads to another page now is read so by every server, whatever led it
/// there: a page made with its address, a draft with an address, another default
/// language.
#[test]
fn a_link_that_is_led_elsewhere_leaves_the_item_cache() {
    run_test(async {
        let app = common::shared_app().await;
        let site = trovato_kernel::tenant_scope::Scope {
            tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
            network_host: false,
        };
        let id = Uuid::now_v7().simple().to_string();
        let menu = format!("m{id}");
        common::defer_menu_cleanup(&app.db, &menu);
        let (made, drafted) = (format!("/made-{id}"), format!("/drafted-{id}"));
        let mut links = Vec::new();
        for path in [&made, &drafted] {
            links.push(
                trovato_kernel::tenant_scope::scope(
                    site,
                    MenuLink::create(
                        &app.db,
                        CreateMenuLink {
                            menu_name: Some(menu.clone()),
                            path: path.clone(),
                            title: "Led".to_string(),
                            parent_id: None,
                            weight: None,
                            hidden: None,
                            plugin: None,
                            stage_id: None,
                        },
                    ),
                )
                .await
                .expect("make a link")
                .id,
            );
        }
        let (pool, of) = (app.db.clone(), links.clone());
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(of)
                .execute(&pool)
                .await
                .expect("remove the links");
        });
        let target = async |link: Uuid| {
            assert!(
                trovato_kernel::cache::generation::settled(std::time::Duration::from_secs(20))
                    .await,
                "the servers are told"
            );
            let item = trovato_kernel::tenant_scope::scope(site, app.state.items().load(link))
                .await
                .expect("read the link's item")
                .expect("the link is there");
            (item.title, item.fields["link"].get("target_item").cloned())
        };
        for link in &links {
            assert_eq!(target(*link).await.1, None);
        }

        // A moderated type: a draft of a published page is a revision ahead of it.
        let item_type = format!("led_{}", &id[20..]);
        let settings = serde_json::json!({ "fields": [], "moderation": true });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, 'Of one test', true, 'Title', 'core', $2)",
        )
        .bind(&item_type)
        .bind(&settings)
        .execute(&app.db)
        .await
        .expect("make a moderated type");
        let (pool, of) = (app.db.clone(), item_type.clone());
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(of)
                .execute(&pool)
                .await
                .expect("remove the type");
        });
        app.state
            .content_types()
            .replace(&item_type, &item_type, None, settings)
            .await
            .expect("load the type");
        let admin = trovato_kernel::tap::UserContext::administrator(Uuid::nil(), Vec::new());
        let input = |title: &str| trovato_kernel::models::CreateItem {
            item_type: item_type.clone(),
            title: title.to_string(),
            author_id: Uuid::nil(),
            status: None,
            promote: Some(0),
            sticky: Some(0),
            fields: Some(serde_json::json!({})),
            stage_id: Some(LIVE_STAGE_ID),
            language: Some("en".to_string()),
            log: None,
        };
        let page = trovato_kernel::tenant_scope::scope(
            site,
            app.state.items().create_addressed(
                input("Made"),
                None,
                Some("published"),
                None,
                AliasWrite::Set(made.clone()),
                &admin,
            ),
        )
        .await
        .expect("make a page")
        .id;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM url_alias WHERE item_id = $1",
                "DELETE FROM item WHERE id = $1",
            ] {
                sqlx::query(sql)
                    .bind(page)
                    .execute(&pool)
                    .await
                    .expect("remove the page");
            }
        });
        assert_eq!(target(links[0]).await.1, Some(serde_json::json!(page)));
        assert_eq!(target(links[1]).await.1, None);

        trovato_kernel::tenant_scope::scope(
            site,
            app.state.items().update_addressed(
                page,
                serde_json::from_value(serde_json::json!({ "title": "Drafted" })).unwrap(),
                Some("draft"),
                None,
                AliasWrite::Set(drafted.clone()),
                &admin,
            ),
        )
        .await
        .expect("save a draft at another address")
        .expect("the page is there");
        assert_eq!(target(links[1]).await.1, Some(serde_json::json!(page)));

        // The default is every test's, so it is stored as it is: what a server read
        // before goes all the same.
        assert_eq!(target(links[0]).await.0, "Led");
        sqlx::query("UPDATE item SET title = 'Read again' WHERE id = $1")
            .bind(links[0])
            .execute(&app.db)
            .await
            .unwrap();
        let default = Language::get_default(&app.db).await.unwrap().unwrap();
        Language::upsert(
            &app.db,
            CreateLanguage {
                id: default.id,
                label: default.label,
                weight: Some(default.weight),
                is_default: Some(true),
                direction: Some(default.direction),
            },
        )
        .await
        .expect("store the default language");
        assert_eq!(target(links[0]).await.0, "Read again");
    });
}

/// The language of a link and of a tile means nothing, so it keeps none from being
/// deleted: they go to the default language. A page's keeps it.
#[test]
fn a_language_that_only_links_and_tiles_have_can_be_deleted() {
    run_test(async {
        let db = &host_app().db;
        let language = format!("qx-{}", &Uuid::now_v7().simple().to_string()[24..]);
        Language::upsert(
            db,
            CreateLanguage {
                id: language.clone(),
                label: "Of links".to_string(),
                weight: None,
                is_default: None,
                direction: None,
            },
        )
        .await
        .expect("add a language");
        let (db_after, owned) = (db.clone(), language.clone());
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM language WHERE id = $1")
                .bind(owned)
                .execute(&db_after)
                .await
                .expect("remove the language");
        });
        // After the language, so that it goes before it, whatever fails.
        let site = own_site("bg15u-lang").await;
        let link = link(&site, "/of-a-language").await;
        let page = Uuid::now_v7();
        for (id, kind) in [(page, "page"), (Uuid::now_v7(), "menu")] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                                   stage_id, language, item_group_id, tenant_id) \
                 SELECT $1, t.type, 'Of a language', $2, 1, 0, 0, '{}', $3, $4, $1, $5 \
                 FROM item_type t WHERE t.type = $6 LIMIT 1",
            )
            .bind(id)
            .bind(Uuid::nil())
            .bind(LIVE_STAGE_ID)
            .bind(&language)
            .bind(site.tenant)
            .bind(kind)
            .execute(db)
            .await
            .expect("store an item");
        }
        sqlx::query("UPDATE item SET language = $2 WHERE id = $1")
            .bind(link.id)
            .bind(&language)
            .execute(db)
            .await
            .unwrap();
        let kinds = |language: String| async move {
            sqlx::query_scalar::<_, i16>(
                "SELECT kind FROM item WHERE tenant_id = $1 AND language = $2 \
                 AND title IN ('Of a language', 'Link to /of-a-language') ORDER BY kind",
            )
            .bind(site.tenant)
            .bind(language)
            .fetch_all(db)
            .await
            .unwrap()
        };
        assert_eq!(kinds(language.clone()).await, [0, 6, 7]);

        let refused = Language::delete(db, &language).await.unwrap_err();
        assert!(refused.to_string().contains("1 item(s)"), "{refused:#}");
        assert_eq!(
            kinds(language.clone()).await,
            [0, 6, 7],
            "nothing is changed"
        );
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(page)
            .execute(db)
            .await
            .unwrap();
        assert!(
            Language::delete(db, &language)
                .await
                .expect("delete the language")
        );
        let default = Language::get_default(db).await.unwrap().unwrap().id;
        assert_eq!(kinds(default).await, [6, 7]);
    });
}

/// A language deleted while a link is saved waits for the link's menu before it
/// holds the language or the link, both of which that save may ask for next.
#[test]
fn a_deleted_language_waits_for_the_menus_of_its_links_before_it_holds_them() {
    run_test(async {
        let db = &host_app().db;
        let language = format!("qx-{}", &Uuid::now_v7().simple().to_string()[24..]);
        Language::upsert(
            db,
            CreateLanguage {
                id: language.clone(),
                label: "Of a held link".to_string(),
                weight: None,
                is_default: None,
                direction: None,
            },
        )
        .await
        .expect("add a language");
        let (db_after, owned) = (db.clone(), language.clone());
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM language WHERE id = $1")
                .bind(owned)
                .execute(&db_after)
                .await
                .expect("remove the language");
        });
        // After the language, so that it goes before it, whatever fails.
        let site = own_site("bg15u-lang-lock").await;
        let link = link(&site, "/held").await;
        sqlx::query("UPDATE item SET language = $2 WHERE id = $1")
            .bind(link.id)
            .bind(&language)
            .execute(db)
            .await
            .unwrap();

        let mut save = db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM menu WHERE tenant_id = $1 AND name = 'side' \
             FOR NO KEY UPDATE",
        )
        .bind(site.tenant)
        .fetch_one(&mut *save)
        .await
        .expect("hold the menu");
        let (pool, id) = (db.clone(), language.clone());
        let delete = tokio::spawn(async move { Language::delete(&pool, &id).await });
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(db)
        .await
        .unwrap()
        {
            assert!(
                !delete.is_finished(),
                "it changes the menu's links unlocked"
            );
            tokio::task::yield_now().await;
        }
        let free = sqlx::query(
            "SELECT 1 FROM language g, item i WHERE g.id = $1 AND i.id = $2 \
             FOR KEY SHARE OF g, i NOWAIT",
        )
        .bind(&language)
        .bind(link.id)
        .execute(&mut *save)
        .await;
        save.rollback().await.unwrap();
        assert!(delete.await.unwrap().expect("delete the language"));
        free.expect("the language or the link is locked by a delete that waits for the menu");
    });
}
