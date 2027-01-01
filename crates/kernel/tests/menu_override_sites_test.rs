#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Each hosted site says for itself how the entries of plugins look in its menus (BG15
//! part 21, decision 5): what one site stores no other site reads, lists or draws.
//!
//! One `host` mode app on a scratch database of this process, with `test_menu_entries`
//! (entries under `/user`) and `test_main_entries`, which the operator gives to the sites
//! it names. Each test has sites of its own.
//! Requires Postgres (a user allowed to create a database), Redis, and the plugins built
//! (`./scripts/ci-build-plugins.sh`).

mod common;
#[path = "common/menu_sites.rs"]
mod menu_sites;

use axum::http::StatusCode;
use common::TestApp;
use menu_sites::*;
use serde_json::{Value, json};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use uuid::Uuid;

/// Run on every site.
const ACCOUNT: &str = "test_menu_entries";
/// Given by the operator to the sites it names.
const ASSIGNED: &str = "test_main_entries";
const MINE: &str = "/user/{uid}/test-menu-entries";
const EXTRA: &str = "/test-menu-entries/extra";
const SET: &str = "menu_override_set";
const FORM: &str = "menu_override_form";

fn network() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg15vos").await;
                let url = db.url();
                for name in [ACCOUNT, ASSIGNED] {
                    trovato_kernel::plugin::status::install_plugin(db.pool(), name, "1.0.0")
                        .await
                        .expect("enable the plugin");
                }
                site_plugins::set_policy(db.pool(), ACCOUNT, SitePolicy::Required)
                    .await
                    .expect("on every site");
                site_plugins::set_policy(db.pool(), ASSIGNED, SitePolicy::OperatorAssigned)
                    .await
                    .expect("where the operator says");
                db.keep_until_exit().await;
                let plugins = common::project_root().join("plugins");
                let dir = tempfile::tempdir().expect("a plugins directory");
                for name in [ACCOUNT, ASSIGNED] {
                    std::fs::create_dir(dir.path().join(name)).unwrap();
                    for file in [format!("{name}.wasm"), format!("{name}.info.toml")] {
                        std::fs::copy(
                            plugins.join(name).join(&file),
                            dir.path().join(name).join(&file),
                        )
                        .unwrap_or_else(|e| panic!("copy {file} (build the plugins first): {e}"));
                    }
                }
                let from = dir.path().to_path_buf();
                let app = TestApp::with_config(move |config| {
                    config.database_url = url;
                    config.plugins_dirs = vec![from];
                    config.disabled_plugins = Vec::new();
                    config.database_max_connections = 8;
                    config.themes_dirs = vec![common::project_root().join("themes")];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await;
                dir.close().expect("remove the plugins directory");
                app
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

fn on_the_network<F: std::future::Future<Output = ()>>(test: F) {
    network();
    common::run_test(test);
}

async fn settings(tenant: Uuid, menu: &str) -> Value {
    sqlx::query_scalar("SELECT settings FROM menu WHERE tenant_id = $1 AND name = $2")
        .bind(tenant)
        .bind(menu)
        .fetch_optional(&app().db)
        .await
        .expect("the menu's settings")
        .unwrap_or_else(|| json!({}))
}

/// One site renames and hides the account entries; the other's, and the network's, stay as
/// the plugin says. Neither reads the other's by a screen or a tool.
#[test]
fn what_one_site_says_no_other_site_reads() {
    on_the_network(async {
        let (a, b) = (seed_site("bg15voa").await, seed_site("bg15vob").await);
        let (by_a, by_b) = (a.owner().await, b.owner().await);
        let form = format!(
            "{MENUS}/account/override?path={}",
            urlencoding::encode(MINE)
        );
        saved(&by_a.submit(&form, FORM, &[("title", "Mine on A")]).await);

        assert!(by_a.page("/").await.contains(">Mine on A<"));
        let theirs = by_b.page("/").await;
        assert!(theirs.contains(">Test menu mine<"), "{theirs}");
        let admin = a.network_admin().await;
        let admin = Browser::sign_in(NETWORK_HOST, &admin).await;
        assert!(admin.page("/").await.contains(">Test menu mine<"));

        for page in [form.clone(), format!("{MENUS}/account")] {
            assert!(by_a.page(&page).await.contains("Mine on A"), "{page}");
            assert!(!by_b.page(&page).await.contains("Mine on A"), "{page}");
        }
        let read = b.tool("menu_get", json!({ "name": "account" })).await;
        assert!(!read.unwrap().to_string().contains("Mine on A"));

        // B says its own, and takes nothing of A's away.
        b.tool(
            SET,
            json!({ "menu_name": "account", "path": MINE, "shown": false }),
        )
        .await
        .expect("hide it on B");
        b.tool(SET, json!({ "menu_name": "account", "path": MINE }))
            .await
            .expect("and show it again");
        assert_eq!(
            settings(a.tenant, "account").await["overrides"],
            json!({ MINE: { "title": "Mine on A" } })
        );
        assert_eq!(settings(b.tenant, "account").await, json!({}));
        assert_eq!(settings(DEFAULT_TENANT_ID, "account").await, json!({}));

        // The network's own is the network's.
        let network = admin.submit(&form, FORM, &[("title", "Ours")]).await;
        saved(&network);
        assert!(by_a.page("/").await.contains(">Mine on A<"));
        assert!(!by_b.page("/").await.contains(">Ours<"));
        let tenant = DEFAULT_TENANT_ID;
        assert_eq!(
            settings(tenant, "account").await["overrides"],
            json!({ MINE: { "title": "Ours" } })
        );
    });
}

/// A hosted site's main navigation is its own links, so its `main` menu has no entry to
/// override.
#[test]
fn the_main_menu_of_a_hosted_site_has_no_entries() {
    on_the_network(async {
        let a = seed_site("bg15vomain").await;
        let owner = a.owner().await;
        let html = owner.page(&format!("{MENUS}/main")).await;
        assert!(!html.contains("id=\"plugin-entries\""), "{html}");
        let input = json!({ "menu_name": "main", "path": "/", "title": "Start" });
        assert!(a.tool(SET, input).await.is_err());
        let form = format!("{MENUS}/main/override?path=/");
        assert_eq!(owner.get(&form).await.status, StatusCode::NOT_FOUND);
    });
}

/// An entry of a plugin the site does not run, or that the operator gave it, is named on
/// none of the site's screens, and by no refusal.
#[test]
fn the_entries_of_a_plugin_the_site_does_not_choose_are_not_named() {
    on_the_network(async {
        let (with, without) = (seed_site("bg15vowith").await, seed_site("bg15vono").await);
        site_plugins::set_for_site(&app().db, &with.machine, ASSIGNED, true)
            .await
            .expect("give the plugin to the site");
        for site in [&with, &without] {
            let owner = site.owner().await;
            let drawn = owner.page("/").await.contains(">Test main account<");
            assert_eq!(drawn, site.tenant == with.tenant, "it runs on the one");
            for menu in ["main", "account"] {
                let html = owner.page(&format!("{MENUS}/{menu}")).await;
                assert!(!html.contains("test-main-entries"), "{html}");
                let read = site.tool("menu_get", json!({ "name": menu })).await;
                assert!(!read.unwrap().to_string().contains("test-main-entries"));
                // Asked for by name, it is as little there as one nobody has.
                let refused = async |path: &str| {
                    let input = json!({ "menu_name": menu, "path": path, "shown": true });
                    site.tool(SET, input)
                        .await
                        .expect_err("no entry here")
                        .to_string()
                };
                assert_eq!(
                    refused("/test-main-entries/apart").await,
                    refused("/nowhere").await
                );
            }
        }
    });
}

/// Who may edit the content of a site and not its menus sets nothing.
#[test]
fn an_editor_of_items_overrides_nothing() {
    on_the_network(async {
        let a = seed_site("bg15voed").await;
        let (id, editor) = a
            .member("writer", &["administer content", "edit any content"])
            .await;
        let form = format!(
            "{MENUS}/account/override?path={}",
            urlencoding::encode(EXTRA)
        );
        assert_eq!(editor.get(&form).await.status, StatusCode::FORBIDDEN);
        let input = json!({ "menu_name": "account", "path": EXTRA, "title": "X" });
        assert!(call(a.tenant, id, SET, input).await.is_err());
        assert_eq!(settings(a.tenant, "account").await, json!({}));
    });
}
