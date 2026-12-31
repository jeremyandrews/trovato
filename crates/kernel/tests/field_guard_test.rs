#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663: when an enabled plugin that implements `tap_field_access` did not
//! load, or fails while answering, no visitor or member can read or change a
//! field it might guard.
//!
//! Each test has a database and a plugins directory of its own
//! (`field_guard_site`), but for the last, which is about the database the tests
//! share. Requires Postgres and Redis.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use field_guard_site::{GUARD, OPEN, PRIVATE, PUBLIC, SECRET, TYPE, ZZ_TYPE};
use field_guard_site::{Site, admin, get, guard_wat, make_item, make_note, manifest};
use field_guard_site::{may, member, visitor};
use trovato_kernel::content::ProfileRows;
use trovato_kernel::plugin::{site_plugins, status};
use trovato_kernel::tenant_scope::{self, Scope};

/// The guard's module is broken: the server starts without it, and hides every
/// field from everyone but administrators. With the guard whole, only the
/// field it denies is hidden.
#[test]
fn a_guard_that_did_not_load_hides_every_field() {
    run_test(async {
        let site = Site::guarded("b663_broken").await;
        let app = site.start().await;
        let note = make_note(&app, "A note").await;
        for user in [visitor(), member()] {
            assert_eq!(may(&app, &user, "view").await, (false, true));
            assert_eq!(may(&app, &user, "edit").await, (false, true));
        }
        let (status, page) = get(&app, &format!("/item/{note}"), "").await;
        assert_eq!(status, 200, "{page}");
        assert!(page.contains(OPEN) && !page.contains(SECRET), "{page}");
        drop(app);

        std::fs::write(site.guard_file("wasm"), "not a module").unwrap();
        let app = site.start().await;
        for user in [visitor(), member()] {
            assert_eq!(may(&app, &user, "view").await, (false, false));
            assert_eq!(may(&app, &user, "edit").await, (false, false));
        }
        assert_eq!(may(&app, &admin(), "view").await, (true, true));
        assert_eq!(may(&app, &admin(), "edit").await, (true, true));
        let (status, page) = get(&app, &format!("/item/{note}"), "").await;
        assert_eq!(status, 200, "{page}");
        assert!(page.contains("A note"), "the title stays: {page}");
        assert!(!page.contains(SECRET), "the private note is shown");
        assert!(!page.contains(OPEN), "every field is hidden");
    });
}

/// The guard traps, then never returns: all the fields asked about are hidden,
/// and the next request, which it answers, is not held to that.
#[test]
fn a_guard_that_fails_to_answer_hides_the_fields_of_that_request_alone() {
    run_test(async {
        let site = Site::guarded("b663_trap").await;
        let app = site.start().await;
        for (mode, operation) in [
            ("trap", "view"),
            ("trap", "edit"),
            ("junk", "view"),
            ("junk", "edit"),
            ("spin", "view"),
        ] {
            for user in [visitor(), member()] {
                app.state.items().flush_field_access_cache();
                site.guard_mode(mode).await;
                let ask = may(&app, &user, operation);
                let answered = if mode == "spin" {
                    // The CPU budget, spent at once rather than after ten
                    // seconds.
                    let engine = app.state.plugin_runtime().engine().clone();
                    tokio::pin!(ask);
                    loop {
                        tokio::select! {
                            answered = &mut ask => break answered,
                            () = tokio::time::sleep(std::time::Duration::from_millis(5)) => {
                                engine.increment_epoch();
                            }
                        }
                    }
                } else {
                    ask.await
                };
                assert_eq!(answered, (false, false), "{mode} on {operation}");
                site.guard_mode("ok").await;
                assert_eq!(
                    may(&app, &user, operation).await,
                    (false, true),
                    "the next answer is the guard's own, after {mode} on {operation}"
                );
            }
        }
    });
}

/// The guard answers about one type of a page and not about the other: a plugin
/// that did not answer may have hidden any field of either.
#[test]
fn a_page_of_two_types_shows_no_field_when_one_is_not_answered_for() {
    run_test(async {
        let site = Site::guarded("b663_page").await;
        site.add_type(ZZ_TYPE, serde_json::json!({})).await;
        let app = site.start().await;
        let names = vec![PRIVATE.to_string(), PUBLIC.to_string()];
        let mut rows = Vec::new();
        for item_type in [TYPE, ZZ_TYPE] {
            let id = make_item(&app, item_type, "A note").await;
            rows.push((id, item_type.to_string(), names.clone()));
        }
        let items = app.state.items();
        for mode in ["ok", "zz"] {
            site.guard_mode(mode).await;
            for _ in ["either", "first"] {
                items.flush_field_access_cache();
                let page = items
                    .field_access_decisions_page(&visitor(), &rows, "view", &ProfileRows::default())
                    .await;
                assert_eq!(page.len(), 2);
                for decided in page {
                    assert!(!decided[PRIVATE], "{mode}: {decided:?}");
                    assert_eq!(decided[PUBLIC], mode == "ok", "{mode}: {decided:?}");
                }
                rows.reverse();
            }
        }
        items.flush_field_access_cache();
        assert_eq!(may(&app, &visitor(), "view").await, (false, true));
    });
}

/// A plugin that began to guard fields is stored as one before the server
/// answers anyone, or there is no server: the old answer would open every field
/// the day its files cannot be read.
#[test]
fn a_guard_that_cannot_be_stored_as_one_stops_the_start() {
    run_test(async {
        use trovato_kernel::plugin::{PluginConfig, PluginRuntime, discovery};
        let site = Site::guarded("b663_unstored").await;
        site.write(
            "menu_only",
            &manifest("menu_only", "\"tap_menu\"", ""),
            "(module)",
        );
        site.enable("menu_only").await;
        sqlx::raw_sql(
            "UPDATE plugin_status SET guards_fields = false; \
             CREATE FUNCTION refuse_guards() RETURNS trigger LANGUAGE plpgsql \
             AS $$ BEGIN RAISE EXCEPTION 'no'; END $$; \
             CREATE TRIGGER refuse_guards BEFORE UPDATE OF guards_fields ON plugin_status \
             FOR EACH ROW EXECUTE FUNCTION refuse_guards();",
        )
        .execute(site.pool())
        .await
        .unwrap();
        let path = vec![site.plugins.clone()].as_slice().into();
        let found = discovery::discover(&path).await;
        let start = async |plugin: &str| {
            let enabled = std::collections::HashSet::from([plugin.to_string()]);
            let config = PluginConfig {
                max_instances: 50,
                ..PluginConfig::default()
            };
            let mut runtime = PluginRuntime::new(&config).unwrap();
            runtime.load_discovered(&found, &enabled).await.unwrap();
            runtime
                .find_missing_guards(&found, &enabled, site.pool(), true)
                .await
        };
        start("menu_only").await.expect("nothing to store of it");
        let refused = start(GUARD).await.expect_err("the guard is not stored");
        assert!(format!("{refused:#}").contains("could not be stored"));
        sqlx::raw_sql("DROP TRIGGER refuse_guards ON plugin_status")
            .execute(site.pool())
            .await
            .unwrap();
        start(GUARD).await.expect("the control");
    });
}

/// The missing guards of a server just started, and that a visitor and a member
/// are refused every field exactly when there is one. `answers` is what they
/// may see otherwise.
async fn missing(app: &TestApp, what: &str, answers: (bool, bool)) -> Vec<String> {
    let missing = app.state.plugin_runtime().missing_guards();
    let expected = if missing.is_empty() {
        answers
    } else {
        (false, false)
    };
    for user in [visitor(), member()] {
        for operation in ["view", "edit"] {
            let may = may(app, &user, operation).await;
            assert_eq!(may, expected, "{what}, {operation}: {missing:?}");
        }
    }
    assert_eq!(may(app, &admin(), "view").await, (true, true), "{what}");
    assert_eq!(may(app, &admin(), "edit").await, (true, true), "{what}");
    for guard in missing {
        assert!(!guard.reason.trim().is_empty(), "{what} says why");
    }
    missing.iter().map(|guard| guard.plugin.clone()).collect()
}

/// Whatever keeps the plugin from loading, the manifest says it is a guard, or
/// is one of several, or says nothing and nothing was ever stored.
#[test]
fn every_reason_for_not_loading_counts() {
    run_test(async {
        let site = Site::guarded("b663_reasons").await;
        let taps = "\"tap_field_access\"";
        let good = manifest(GUARD, taps, "");
        let wat = guard_wat();
        let dir = site.plugins.join(GUARD);
        let app = Box::pin(site.start()).await;
        assert!(missing(&app, "the control", (false, true)).await.is_empty());
        drop(app);

        let refused = good.replace("[capabilities]", "[capabilities]\nraw_sql = 3");
        let table = good.replace("[capabilities]", "[capabilities]\ndb_tables = [\"users\"]");
        let kind = manifest(GUARD, taps, "item_tap_kinds = [\"no_such_kind\"]");
        for (what, manifest, module) in [
            ("a truncated module", good.as_str(), "(module"),
            ("a manifest that does not parse", "name = [", wat.as_str()),
            ("a refused capability", refused.as_str(), wat.as_str()),
            ("a refused table", table.as_str(), wat.as_str()),
            ("an unknown item kind", kind.as_str(), wat.as_str()),
        ] {
            site.write(GUARD, manifest, module);
            let app = Box::pin(site.start()).await;
            assert_eq!(missing(&app, what, (true, true)).await, [GUARD], "{what}");
        }

        // A module without the taps its manifest lists loads, and never answers.
        site.write(GUARD, &good, "(module (memory (export \"memory\") 1))");
        let app = Box::pin(site.start()).await;
        for user in [visitor(), member()] {
            assert_eq!(may(&app, &user, "view").await, (false, false));
            assert_eq!(may(&app, &user, "edit").await, (false, false));
        }
        drop(app);

        site.write_guard();
        std::fs::remove_file(site.guard_file("wasm")).unwrap();
        let app = Box::pin(site.start()).await;
        assert_eq!(missing(&app, "no module", (true, true)).await, [GUARD]);
        drop(app);

        site.write_guard();
        std::fs::write(dir.join("other.info.toml"), &good).unwrap();
        let app = Box::pin(site.start()).await;
        assert_eq!(missing(&app, "two manifests", (true, true)).await, [GUARD]);
        drop(app);

        // Two directories on the path hold the name.
        site.write_guard();
        let second = tempfile::tempdir().unwrap();
        let copy = second.path().join(GUARD);
        std::fs::create_dir_all(&copy).unwrap();
        for extension in ["wasm", "info.toml"] {
            let file = format!("{GUARD}.{extension}");
            std::fs::copy(dir.join(&file), copy.join(&file)).unwrap();
        }
        let more = second.path().to_path_buf();
        let app = Box::pin(site.start_with(|config| config.plugins_dirs.push(more))).await;
        assert_eq!(
            missing(&app, "two directories", (true, true)).await,
            [GUARD]
        );
        drop(app);

        std::fs::remove_dir_all(&dir).unwrap();
        let app = Box::pin(site.start()).await;
        assert_eq!(missing(&app, "no directory", (true, true)).await, [GUARD]);
        drop(app);

        site.write_guard();
        let app = Box::pin(site.start()).await;
        assert!(missing(&app, "repaired", (false, true)).await.is_empty());
    });
}

/// What a manifest does not say is what was stored when the plugin last loaded,
/// and a plugin nothing is known of counts as a guard. One known to guard
/// nothing hides nothing, broken or not.
#[test]
fn what_a_plugin_was_when_it_loaded_is_remembered() {
    run_test(async {
        let site = Site::bare("b663_stored").await;
        let menu = "(module (memory (export \"memory\") 1) \
             (func (export \"tap_menu\") (param i32 i32) (result i64) i64.const 0))";
        let taps = "\"tap_menu\"";
        site.write("menu_only", &manifest("menu_only", taps, ""), menu);
        site.enable("menu_only").await;
        site.write_guard();
        let app = Box::pin(site.start()).await;
        assert!(missing(&app, "one plugin", (true, true)).await.is_empty());
        let stored: Option<bool> =
            sqlx::query_scalar("SELECT guards_fields FROM plugin_status WHERE name = 'menu_only'")
                .fetch_one(site.pool())
                .await
                .unwrap();
        assert_eq!(stored, Some(false), "stored as it loaded");
        drop(app);

        // Broken, with its manifest whole, and then with neither.
        site.write("menu_only", &manifest("menu_only", taps, ""), "(module");
        let app = Box::pin(site.start()).await;
        assert!(
            missing(&app, "its manifest says no", (true, true))
                .await
                .is_empty()
        );
        assert!(app.state.why_not_loaded("menu_only").is_some());
        drop(app);
        site.write("menu_only", "name = [", menu);
        let app = Box::pin(site.start()).await;
        assert!(
            missing(&app, "the record says no", (true, true))
                .await
                .is_empty()
        );
        drop(app);

        // The same file, and nothing stored.
        sqlx::query("UPDATE plugin_status SET guards_fields = NULL")
            .execute(site.pool())
            .await
            .unwrap();
        let app = Box::pin(site.start()).await;
        assert_eq!(
            missing(&app, "nothing known", (true, true)).await,
            ["menu_only"]
        );
        drop(app);

        // The guard is on the disk and was never enabled; now enabled, it waits
        // for the next start, which is not a failure.
        site.write("menu_only", &manifest("menu_only", taps, ""), menu);
        let app = Box::pin(site.start()).await;
        site.enable(GUARD).await;
        assert!(
            missing(&app, "waits for a restart", (true, true))
                .await
                .is_empty()
        );
        drop(app);
        let app = Box::pin(site.start()).await;
        assert!(missing(&app, "restarted", (false, true)).await.is_empty());
        drop(app);

        // Broken and disabled: its rules stop, as they do when it is whole.
        std::fs::write(site.guard_file("wasm"), "(module").unwrap();
        status::set_status(site.pool(), GUARD, status::STATUS_DISABLED)
            .await
            .unwrap();
        let app = Box::pin(site.start()).await;
        assert!(missing(&app, "disabled", (true, true)).await.is_empty());
    });
}

/// In `host` mode a missing guard hides the fields of the sites that run it, and
/// of the network host, which it does when each of its own plugins runs there.
#[test]
fn a_site_that_does_not_run_the_guard_keeps_its_fields() {
    run_test(async {
        use trovato_kernel::middleware::TenantResolution;
        let site = Site::guarded("b663_sites").await;
        let mut sites = Vec::new();
        for name in ["with-guard", "without-guard"] {
            let made = trovato_kernel::services::tenant_service::create_site_with_new_owner(
                site.pool(),
                name,
                name,
                "owner",
                &format!("owner@{name}.test"),
                Some("guards.test"),
                Some("network.test"),
                None,
            )
            .await
            .expect("make a site");
            sites.push(made.tenant.id);
        }
        for broken in [false, true] {
            if broken {
                std::fs::write(site.guard_file("wasm"), "(module").unwrap();
            }
            let app = Box::pin(site.start_with(|config| {
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some("network.test".to_string());
                config.runtime.base_domain = Some("guards.test".to_string());
            }))
            .await;
            site_plugins::set_policy(site.pool(), GUARD, site_plugins::SitePolicy::SiteChoice)
                .await
                .unwrap();
            site_plugins::set_for_site(site.pool(), "with-guard", GUARD, true)
                .await
                .unwrap();
            site_plugins::reload(site.pool()).await.unwrap();
            let on = async |tenant| {
                let scope = Scope {
                    tenant,
                    network_host: false,
                };
                let app = &app;
                Box::pin(tenant_scope::scope(scope, async move {
                    may(app, &visitor(), "view").await
                }))
                .await
            };
            let runs = if broken {
                (false, false)
            } else {
                (false, true)
            };
            assert_eq!(on(sites[0]).await, runs, "it runs here, broken: {broken}");
            assert_eq!(on(sites[1]).await, (true, true), "broken: {broken}");
            // A job of the whole network asks every plugin.
            assert_eq!(may(&app, &visitor(), "view").await, runs);
        }
    });
}

/// `trovato plugin list` on `site`, as an operator runs it.
async fn plugin_list(site: &Site) -> String {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .args(["plugin", "list"])
        .env("DATABASE_URL", site.url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("PLUGINS_DIR", &site.plugins)
        .env("DATABASE_MAX_CONNECTIONS", "2")
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato plugin list");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

/// The plugin page says at its top which guard is missing, why and both ways out,
/// and each broken plugin's row says it failed; so does `trovato plugin list`.
/// Nobody else is told a path or a reason, and the health probe does not fail.
#[test]
fn an_administrator_is_told_and_nobody_else() {
    run_test(async {
        let site = Site::guarded("b663_told").await;
        let menu = manifest("menu_only", "\"tap_menu\"", "");
        site.write("menu_only", &menu, "(module");
        site.enable("menu_only").await;
        // Known to guard nothing, and its directory is gone.
        site.enable("gone").await;
        sqlx::query("UPDATE plugin_status SET guards_fields = false WHERE name = 'gone'")
            .execute(site.pool())
            .await
            .unwrap();
        let app = Box::pin(site.start()).await;
        let (_, cookies) = common::owned_login(&app, "guards", true).await;
        let (_, page) = get(&app, "/admin/plugins", &cookies).await;
        assert!(
            !page.contains("plugin-missing-guards"),
            "the guard is whole"
        );
        for other in ["menu_only", "gone"] {
            assert!(
                page.contains(&format!("data-plugin-failed=\"{other}\"")),
                "the row of {other} says it failed: {page}"
            );
        }
        let list = plugin_list(&site).await;
        let line = |name: &str| {
            list.lines()
                .find(|line| line.starts_with(name))
                .unwrap_or_else(|| panic!("no {name} in {list}"))
        };
        assert!(!line(GUARD).contains("failed to load"), "{list}");
        for other in ["menu_only", "gone"] {
            assert!(line(other).contains("enabled, failed to load"), "{list}");
        }
        drop(app);

        std::fs::write(site.guard_file("wasm"), "(module").unwrap();
        let app = Box::pin(site.start()).await;
        let (status, page) = get(&app, "/admin/plugins", &cookies).await;
        assert_eq!(status, 200, "{page}");
        let notice = page
            .find("id=\"plugin-missing-guards\"")
            .expect("the notice");
        let table = page.find("plugins-caption").expect("the table");
        assert!(notice < table, "the notice is above the table");
        let rest = &page[notice..table];
        let notice = &rest[..rest.find("plugin-restart-notice").expect("what follows it")];
        assert!(
            notice.contains(GUARD) && !notice.contains("menu_only"),
            "{notice}"
        );
        assert!(notice.contains("restart the server"), "{notice}");
        assert!(notice.contains("disable it below"), "{notice}");
        assert!(
            page.contains(&format!("data-plugin-failed=\"{GUARD}\"")),
            "{page}"
        );
        assert!(page.contains("Enabled, failed to load"), "{page}");
        let list = plugin_list(&site).await;
        let line = list.lines().find(|l| l.starts_with(GUARD)).unwrap();
        assert!(line.contains("enabled, failed to load"), "{list}");
        assert!(list.contains(&format!("  {GUARD}: ")), "the reason: {list}");

        // The same command of a new release, on a site not upgraded yet: it
        // says the same, and does not upgrade it.
        drop(app);
        let before = Site::guarded("b663_before").await;
        sqlx::raw_sql(
            "ALTER TABLE plugin_status DROP COLUMN guards_fields; \
             DROP TABLE search_index_incomplete; \
             DELETE FROM _sqlx_migrations \
             WHERE version = (SELECT max(version) FROM _sqlx_migrations \
                              WHERE description = 'plugin guards fields')",
        )
        .execute(before.pool())
        .await
        .unwrap();
        std::fs::write(before.guard_file("wasm"), "(module").unwrap();
        let list = plugin_list(&before).await;
        assert!(list.contains("enabled, failed to load"), "{list}");
        let upgraded: bool =
            sqlx::query_scalar("SELECT to_regclass('search_index_incomplete') IS NOT NULL")
                .fetch_one(before.pool())
                .await
                .unwrap();
        assert!(!upgraded, "listing applied the migration: {list}");

        let app = Box::pin(site.start()).await;
        let note = make_note(&app, "A note").await;
        let (_, member) = common::user_holding(&app, "guards", &["access content"]).await;
        let path = site.plugins.display().to_string();
        for cookies in ["", member.as_str()] {
            let (status, page) = get(&app, "/admin/plugins", cookies).await;
            assert_ne!(status, 200, "{page}");
            for page in [page, get(&app, &format!("/item/{note}"), cookies).await.1] {
                assert!(!page.contains(GUARD) && !page.contains(&path), "{page}");
                assert!(!page.contains("did not load"), "{page}");
            }
        }
        for probe in ["/health", "/health/ready", "/health/live"] {
            let (status, answer) = get(&app, probe, "").await;
            assert_eq!(status, 200, "{probe}: {answer}");
            assert!(!answer.contains(GUARD), "{probe}: {answer}");
        }
    });
}

/// No cache keeps a page made without its fields: neither the server's page
/// cache nor one in front of it, and a page kept from before is not given either.
#[test]
fn no_cache_shares_a_page_that_lacks_its_fields() {
    run_test(async {
        let site = Site::guarded("b663_cache").await;
        let cached = |config: &mut trovato_kernel::config::Config| {
            config.runtime.page_cache.ttl_secs = 300;
            config.runtime.edge_cache.max_age = 60;
            config.runtime.edge_cache.s_maxage = 600;
        };
        let ask = async |app: &TestApp, path: &str| {
            let answer = app
                .request(
                    Request::get(path)
                        .header(header::HOST, "guards.test")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            let of = |name: &str| {
                let value = answer.headers().get(name);
                value.map_or(String::new(), |v| v.to_str().unwrap().to_string())
            };
            let control = of(header::CACHE_CONTROL.as_str());
            let hit = of("x-trovato-page-cache");
            let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
                .await
                .unwrap();
            (control, hit, String::from_utf8_lossy(&body).into_owned())
        };
        let app = Box::pin(site.start_with(cached)).await;
        // The language is in the address, or no answer is anyone else's.
        let path = format!("/it/item/{}", make_note(&app, "A note").await);

        // A page made while the guard trapped, which the plugin page tells of,
        // then one it answered for.
        site.guard_mode("trap").await;
        let (control, _, body) = ask(&app, &path).await;
        assert!(!body.contains(OPEN) && !body.contains(SECRET), "{body}");
        assert!(control.contains("no-store"), "{control}");
        let (_, cookies) = common::owned_login(&app, "guards", true).await;
        let (_, plugins) = get(&app, "/admin/plugins", &cookies).await;
        let told = plugins
            .split("id=\"plugin-silent-guards\"")
            .nth(1)
            .expect("the notice of a guard that failed to answer");
        assert!(
            told.split("</ul>").next().unwrap().contains(GUARD),
            "{told}"
        );
        site.guard_mode("ok").await;
        let (control, _, body) = ask(&app, &path).await;
        assert!(body.contains(OPEN) && !body.contains(SECRET), "{body}");
        assert!(control.contains("public"), "{control}");
        let (_, hit, body) = ask(&app, &path).await;
        assert!(body.contains(OPEN), "{body}");
        assert_eq!(
            hit.to_lowercase(),
            "hit",
            "the control: a whole page is kept"
        );
        drop(app);

        std::fs::write(site.guard_file("wasm"), "(module").unwrap();
        let app = Box::pin(site.start_with(cached)).await;
        for _ in 0..2 {
            let (control, hit, body) = ask(&app, &path).await;
            assert!(!body.contains(OPEN) && !body.contains(SECRET), "{body}");
            assert!(control.contains("no-store"), "{control}");
            assert_ne!(hit.to_lowercase(), "hit");
        }
    });
}

/// A site with no plugin that guards fields decides as it always did: every
/// field, for everyone, whatever its name.
#[test]
fn a_site_without_a_guard_shows_every_field() {
    run_test(async {
        let site = Site::bare("b663_none").await;
        let app = Box::pin(site.start()).await;
        assert!(missing(&app, "no plugin", (true, true)).await.is_empty());
        let note = make_note(&app, "A note").await;
        let (_, page) = get(&app, &format!("/item/{note}"), "").await;
        assert!(page.contains(OPEN) && page.contains(SECRET), "{page}");
        let names = [
            PRIVATE.to_string(),
            PUBLIC.to_string(),
            "unknown".to_string(),
        ];
        let items = app.state.items();
        let decided = items
            .field_access_decisions(&visitor(), TYPE, &names, "view")
            .await;
        assert!(names.iter().all(|name| decided[name]), "{decided:?}");
    });
}

/// Out of this change's scope, recorded here so that a change to it is seen: a
/// plugin that denies whole items (`tap_item_access`) and does not load denies
/// nothing. A published item was never its to hide, and an unpublished one stays
/// hidden from who has no permission for it, but a member whose permission it
/// would have overruled may do what it denied.
#[test]
fn what_a_missing_plugin_denies_of_whole_items_is_allowed() {
    run_test(async {
        let site = Site::bare("b663_items").await;
        let deny = "(module (memory (export \"memory\") 3) \
             (data (i32.const 71000) \"\\22Deny\\22\") \
             (func (export \"tap_item_access\") (param i32 i32) (result i64) \
             (i64.or (i64.shl (i64.const 71000) (i64.const 32)) (i64.const 6))))";
        let info = manifest("item_guard", "\"tap_item_access\"", "");
        site.write("item_guard", &info, deny);
        site.enable("item_guard").await;
        let app = Box::pin(site.start()).await;
        let published = make_note(&app, "A note").await;
        let hidden = make_note(&app, "An unpublished note").await;
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(hidden)
            .execute(site.pool())
            .await
            .unwrap();
        drop(app);
        for broken in [false, true] {
            if broken {
                site.write("item_guard", &info, "(module");
            }
            let app = Box::pin(site.start()).await;
            assert_eq!(app.state.why_not_loaded("item_guard").is_some(), broken);
            let items = app.state.items();
            let allowed = async |id, user, operation| {
                let item = items.load(id).await.unwrap().unwrap();
                items.check_access(&item, operation, &user).await.unwrap()
            };
            for user in [visitor(), member()] {
                assert!(allowed(published, user, "view").await, "broken: {broken}");
            }
            assert!(
                !allowed(hidden, visitor(), "view").await,
                "broken: {broken}"
            );
            assert!(!allowed(published, visitor(), "edit").await);
            assert_eq!(allowed(published, member(), "edit").await, broken);
            assert_eq!(allowed(hidden, member(), "edit").await, broken);
        }
    });
}

/// The tests sharing a database enable fixtures there under names of their own,
/// which no other server finds. A server another test starts meanwhile shows its
/// fields: it is not one of the project's plugins that is missing.
#[test]
fn a_fixture_another_test_enables_on_the_shared_database_hides_nothing() {
    run_test(async {
        trovato_test_utils::env::load_dotenv();
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        common::ensure_database_migrated(&url).await;
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let name = format!("b663_fixture_{}", uuid::Uuid::now_v7().simple());
        let (db, fixture) = (pool.clone(), name.clone());
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(&fixture)
                .execute(&db)
                .await;
        });
        status::install_plugin(&pool, &name, "1.0.0").await.unwrap();
        let app = TestApp::with_config(|config| config.database_max_connections = 4).await;
        assert!(!app.state.items().field_guard_missing(), "{name}");
    });
}
