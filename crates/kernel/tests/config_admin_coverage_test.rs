#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every config entity type either has an admin screen or is recorded as
//! deliberately import-only.
//!
//! `ROADMAP.md` sets the 1.0 bar as "a site can be built, configured and operated
//! through the interface". `KNOWN-ISSUES.md` lists the settings that have no screen,
//! and a list kept by hand drifts: menus were once said to have a screen, and did
//! not have one.
//!
//! So the list is a table here, and this file is the audit. For each of the
//! config entity types it is one of two things:
//!
//! - **`Screen`** — a path that must actually serve for an administrator. Not "a
//!   route exists": a real request, because a route that 500s is not a screen.
//! - **`ImportOnly`**: the name of the type's file, which must appear in
//!   `KNOWN-ISSUES.md`. Deciding that a type stays import-only is legitimate;
//!   deciding it silently is not.
//!
//! The table is asserted to cover `ENTITY_TYPE_ORDER` exactly, so adding a config
//! entity type without deciding which of the two it is **fails this test**. That is
//! the mechanism, and it is the only part of this file that will still be earning its
//! keep in a year.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, project_root, run_test, shared_app};
use trovato_kernel::config_storage::yaml::ENTITY_TYPE_ORDER;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::plugin::runtime::PluginRuntime;
use trovato_kernel::routes::sitemap::AI_CRAWLERS;
use uuid::Uuid;

/// How a config entity type is managed.
enum Coverage {
    /// An admin path that must serve. The second element says which plugin gates it,
    /// if any: a gated route 404s until the plugin is enabled, which is correct
    /// behaviour and would otherwise look like a missing screen. It is the name
    /// `enabled_plugins()` holds (`trovato_categories`); a bare `categories`
    /// enabled nothing, and the screen served only when another test had
    /// already enabled the real plugin.
    Screen(&'static str, Option<&'static str>),
    /// Deliberately import-only. The string is the name of the file that holds the
    /// setting, and must appear in `KNOWN-ISSUES.md`, where an operator will find it.
    ImportOnly(&'static str),
}

use Coverage::{ImportOnly, Screen};

/// The audit. One row per config entity type, no exceptions.
const COVERAGE: &[(&str, Coverage)] = &[
    ("variable", Screen("/admin/config/site", None)),
    ("language", Screen("/admin/config/languages", None)),
    ("role", Screen("/admin/people/roles", None)),
    ("item_type", Screen("/admin/structure/types", None)),
    (
        "category",
        Screen("/admin/structure/categories", Some("trovato_categories")),
    ),
    // Tags are managed per category, so the path carries one; the test seeds it.
    (
        "tag",
        Screen(
            "/admin/structure/categories/cfgaudit_topics/tags",
            Some("trovato_categories"),
        ),
    ),
    // Per content type, so the path carries one: the tutorial's `conference`.
    (
        "search_field_config",
        Screen("/admin/structure/types/conference/search", None),
    ),
    ("gather_query", Screen("/admin/gather", None)),
    ("stage", Screen("/admin/structure/stages", None)),
    ("url_alias", Screen("/admin/structure/aliases", None)),
    ("item", Screen("/admin/content", None)),
    // Per item, so the path carries one: the test seeds it. Gated on the
    // translation plugin, like every other translation route.
    (
        "item_translation",
        Screen(
            "/admin/content/019417ad-0000-7000-8000-0000cf9a1d17/translate",
            Some("trovato_content_translation"),
        ),
    ),
    // Files have the media screen: list, upload, alt text and delete.
    ("file", Screen("/admin/content/files", None)),
    ("plugin_status", Screen("/admin/plugins", None)),
    ("tile", Screen("/admin/structure/tiles", None)),
    ("menu", Screen("/admin/structure/menus", None)),
    ("menu_link", Screen("/admin/structure/menus", None)),
    ("text_format", Screen("/admin/config/formats", None)),
    // Its screen is B478j's; until then the config set is how it is edited.
    ("lens", ImportOnly("lens.{item_type}.{lens}.yml")),
    // Its screen is B294b's; until then the config set is how it is edited.
    ("vote_kind", ImportOnly("vote_kind.{name}.yml")),
];

async fn admin_cookies(app: &TestApp) -> String {
    let name = format!("cfgaudit_{}", Uuid::now_v7().simple());
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    app.login(&name, "test-password-123").await
}

/// The audit covers every config entity type, and nothing that is not one.
///
/// This is the test that makes the rest of the file hard to forget: a new config
/// entity type fails here until somebody decides whether it gets a screen.
#[test]
fn the_audit_covers_every_config_entity_type() {
    let audited: Vec<&str> = COVERAGE.iter().map(|(name, _)| *name).collect();

    for entity_type in ENTITY_TYPE_ORDER {
        assert!(
            audited.contains(entity_type),
            "config entity type '{entity_type}' is not in this file's audit table. \
             Decide whether it gets an admin screen or is deliberately import-only, \
             add the row, and if it is import-only say so in KNOWN-ISSUES.md."
        );
    }

    for name in &audited {
        assert!(
            ENTITY_TYPE_ORDER.contains(name),
            "'{name}' is audited here but is not a config entity type any more; \
             remove the row"
        );
    }

    assert_eq!(
        audited.len(),
        ENTITY_TYPE_ORDER.len(),
        "the audit table must have exactly one row per config entity type"
    );
}

/// Every type the audit claims has a screen has one that serves.
#[test]
fn every_claimed_screen_actually_serves() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app).await;

        // The tutorial content type, for the per-type search configuration screen.
        app.ensure_conference_type().await;

        // A category, for the per-category tag screen. Idempotent, and named so it
        // cannot collide with a real one.
        sqlx::query(
            "INSERT INTO category (id, label, description, hierarchy, weight) \
             VALUES ('cfgaudit_topics', 'Audit Topics', NULL, 0, 0) \
             ON CONFLICT (tenant_id, id) DO NOTHING",
        )
        .execute(&app.db)
        .await
        .expect("seed a category for the tag screen");

        // An item, for the per-item translation screen. The translation table
        // belongs to the plugin, so its migration has to have run before the
        // screen can list anything; enabling the plugin does not run it.
        common::ensure_translation_table(app);

        // Fixed id so the audit path above can name it; anonymous author, like
        // a config-imported item.
        app.ensure_conference_items().await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed,                                promote, sticky, language)              VALUES ('019417ad-0000-7000-8000-0000cf9a1d17', 'conference',                      'Audit Translation Subject',                      '00000000-0000-0000-0000-000000000000', 1, '{}'::jsonb,                      EXTRACT(EPOCH FROM NOW())::bigint, EXTRACT(EPOCH FROM NOW())::bigint,                      0, 0, 'en')              ON CONFLICT (id) DO NOTHING",
        )
        .execute(&app.db)
        .await
        .expect("seed an item for the translation screen");

        for (entity_type, coverage) in COVERAGE {
            let Screen(path, gate) = coverage else {
                continue;
            };
            if let Some(plugin) = gate {
                app.ensure_plugin_enabled(plugin).await;
            }

            let response = app
                .request_with_cookies(Request::get(*path).body(Body::empty()).unwrap(), &cookies)
                .await;

            assert_eq!(
                response.status(),
                StatusCode::OK,
                "the {entity_type} screen at {path} must serve for an administrator, \
                 got {}. Either the screen is broken or this audit is out of date.",
                response.status()
            );
        }
    });
}

/// A screen is a screen for administrators only.
///
/// Not a completeness claim about permissions — that is each screen's own business —
/// but a floor: nothing in the audit is reachable by an anonymous visitor.
#[test]
fn no_claimed_screen_is_open_to_an_anonymous_visitor() {
    run_test(async {
        let app = shared_app().await;

        for (entity_type, coverage) in COVERAGE {
            let Screen(path, _) = coverage else {
                continue;
            };
            let response = app
                .request(Request::get(*path).body(Body::empty()).unwrap())
                .await;
            assert_ne!(
                response.status(),
                StatusCode::OK,
                "the {entity_type} screen at {path} served an anonymous visitor"
            );
        }
    });
}

/// `KNOWN-ISSUES.md` names the file of every import-only type.
#[test]
fn every_import_only_type_is_documented_as_a_decision() {
    let known_issues =
        std::fs::read_to_string(project_root().join("KNOWN-ISSUES.md")).expect("KNOWN-ISSUES.md");

    for (entity_type, coverage) in COVERAGE {
        let ImportOnly(file) = coverage else {
            continue;
        };
        assert!(
            known_issues.contains(file),
            "'{entity_type}' is import-only by decision, so KNOWN-ISSUES.md must say \
             so. Expected to find: {file:?}"
        );
    }
}

/// `README.md` does not say that something with a screen is set by config import
/// instead.
#[test]
fn the_readme_calls_nothing_with_a_screen_import_only() {
    let readme = std::fs::read_to_string(project_root().join("README.md")).expect("README.md");

    for clause in readme
        .split([';', '.', '\n'])
        .filter(|c| c.contains("config import"))
    {
        let words: Vec<&str> = clause
            .split(|c: char| !c.is_ascii_alphabetic())
            .map(|w| w.strip_suffix('s').unwrap_or(w))
            .collect();
        for (entity_type, coverage) in COVERAGE {
            assert!(
                !matches!(coverage, Screen(..)) || !words.contains(entity_type),
                "README.md says '{entity_type}' is set by config import, and this audit \
                 says it has a screen: {clause}"
            );
        }
    }
}

/// The value of the `<input>` named `name` in `html`, as rendered.
fn input_value(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle).expect("the input is on the form");
    let start = html[..at].rfind('<').expect("an opening tag");
    let end = at + html[at..].find('>').expect("a closing bracket");
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#).expect("a value") + 7;
    let vend = tag[vat..].find('"').expect("a closing quote") + vat;
    tag[vat..vend].to_string()
}

/// B358: every `AI_CRAWLERS` key and `robots_txt_custom` round trip through
/// `/admin/config/site`: posted on the form, stored under their own
/// `site_config` key, served by `/robots.txt`, and shown checked on the form
/// again, so a broken save mapping for any one of them fails here.
#[test]
fn ai_crawler_and_robots_txt_custom_keys_round_trip_through_the_site_form() {
    run_test(async {
        let app = shared_app().await;
        common::hold_across_processes(&app.db, "site_config:robots_and_crawlers").await;
        common::USER_REGISTRATION.hold().await;
        let cookies = admin_cookies(app).await;

        // The form saves every setting it carries, so put back every key it
        // writes, present or absent, in the default tenant.
        let mut keys: Vec<&'static str> = AI_CRAWLERS.iter().map(|(_, key)| *key).collect();
        keys.extend([
            "robots_txt_custom",
            "site_name",
            "site_slogan",
            "site_mail",
            "site_front_page",
            "items_per_page",
            "user_registration",
            "allow_user_registration",
            "notify_admin_on_register",
            trovato_kernel::update_status::UPDATE_CHECK_KEY,
            trovato_kernel::content::view_counter::SETTING_KEY,
        ]);
        let mut before: Vec<(&'static str, Option<serde_json::Value>)> = Vec::new();
        for key in keys {
            before.push((key, SiteConfig::get(&app.db, key).await.unwrap()));
        }
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for (key, value) in before {
                match value {
                    Some(v) => {
                        let _ = SiteConfig::set(&db, key, v).await;
                    }
                    // Scoped to the default tenant, as `SiteConfig` is: a
                    // row another tenant owns under the same key is not ours.
                    None => {
                        let _ = SiteConfig::delete(&db, key).await;
                    }
                }
            }
        });

        let get = |uri: &'static str, cookies: String| async move {
            let response = app
                .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), &cookies)
                .await;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        };

        let (status, html) = get("/admin/config/site", cookies.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("Search engines"),
            "the site form must carry the Search engines section"
        );

        // Post the form back as the browser would, with every crawler
        // checked and the custom text set.
        let mut body = format!(
            "_token={}&_form_build_id={}&site_name={}&site_mail={}&front_page={}&items_per_page={}&registration_mode={}&robots_txt_custom={}",
            urlencoding::encode(&input_value(&html, "_token")),
            urlencoding::encode(&input_value(&html, "_form_build_id")),
            urlencoding::encode(&SiteConfig::site_name(&app.db).await.unwrap()),
            urlencoding::encode("audit@example.com"),
            urlencoding::encode(
                &SiteConfig::front_page(&app.db)
                    .await
                    .unwrap()
                    .unwrap_or_default()
            ),
            urlencoding::encode("10"),
            urlencoding::encode(
                trovato_kernel::models::RegistrationMode::load(&app.db)
                    .await
                    .as_str()
            ),
            urlencoding::encode("User-agent: Audit\nDisallow: /"),
        );
        for (_, key) in AI_CRAWLERS {
            body.push_str(&format!("&{key}=1"));
        }
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri("/admin/config/site")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(response.status().is_redirection(), "{}", response.status());

        for (agent, key) in AI_CRAWLERS {
            assert_eq!(
                SiteConfig::get(&app.db, key).await.unwrap(),
                Some(serde_json::json!(true)),
                "{agent} must be stored under {key}"
            );
        }
        assert_eq!(
            SiteConfig::get(&app.db, "robots_txt_custom").await.unwrap(),
            Some(serde_json::json!("User-agent: Audit\nDisallow: /"))
        );

        let (_, robots) = get("/robots.txt", String::new()).await;
        for (agent, _) in AI_CRAWLERS {
            assert!(
                robots.contains(&format!("User-agent: {agent}\nDisallow: /")),
                "{agent} must be blocked in robots.txt: {robots}"
            );
        }
        assert!(robots.contains("User-agent: Audit"), "got {robots}");

        // And the form shows every one checked.
        let (_, html) = get("/admin/config/site", cookies.clone()).await;
        for (agent, key) in AI_CRAWLERS {
            let at = html
                .find(&format!(r#"name="{key}""#))
                .unwrap_or_else(|| panic!("the {agent} toggle ({key}) must be on the form"));
            let tag = &html[html[..at].rfind('<').unwrap()..at + html[at..].find('>').unwrap()];
            assert!(tag.contains("checked"), "{agent} must show checked: {tag}");
        }
    });
}

/// B358: every stock plugin manifest declaring `[config.settings]` gets a
/// settings screen that serves for an administrator and not for an
/// anonymous visitor.
#[test]
fn every_stock_plugin_declaring_settings_has_a_working_screen() {
    run_test(async {
        let root = project_root();
        // The plugin runtime holds only plugins enabled when the app boots, so
        // the declaring ones are found first and enabled for the boot.
        let discovered = PluginRuntime::discover_plugins(&[root.join("plugins")]).await;
        let declaring: Vec<String> = discovered
            .iter()
            .filter(|(_, (info, _))| info.config.declares_settings())
            .map(|(name, _)| name.clone())
            .collect();
        let boot = declaring.clone();
        let handle = common::shared_runtime_handle();
        let app = std::thread::spawn(move || {
            handle.block_on(async {
                // `edge_cache_test` enables one of them too, and switches it off.
                let names: Vec<&str> = boot.iter().map(String::as_str).collect();
                common::plugin_turns::in_plugin_status_turns(
                    &names,
                    common::boot_with_plugins_enabled(&names, |config| {
                        config.templates_dirs = vec![root.join("templates")];
                        config.plugins_dirs = vec![root.join("plugins")];
                    }),
                )
                .await
            })
        })
        .join()
        .expect("settings coverage app init thread panicked");
        assert!(
            !declaring.is_empty(),
            "at least trovato_captcha must declare a setting"
        );

        let cookies = admin_cookies(&app).await;
        for name in &declaring {
            app.ensure_plugin_enabled(name).await;
            let path = format!("/admin/plugins/{name}/settings");

            let response = app
                .request_with_cookies(Request::get(&path).body(Body::empty()).unwrap(), &cookies)
                .await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{path} must serve for an administrator"
            );

            let response = app
                .request(Request::get(&path).body(Body::empty()).unwrap())
                .await;
            assert_ne!(
                response.status(),
                StatusCode::OK,
                "{path} must refuse an anonymous visitor"
            );
        }
    });
}

/// And the documentation does not claim a screen exists where the audit says none
/// does, which is the specific way this drifted before.
#[test]
fn the_documentation_does_not_claim_a_screen_that_the_audit_denies() {
    let known_issues =
        std::fs::read_to_string(project_root().join("KNOWN-ISSUES.md")).expect("KNOWN-ISSUES.md");

    let claim_line = known_issues
        .lines()
        .find(|line| line.contains("do have admin screens"));

    if let Some(line) = claim_line {
        for (entity_type, coverage) in COVERAGE {
            if matches!(coverage, ImportOnly(_)) {
                // The plural the prose uses.
                let plural = format!("{entity_type}s");
                assert!(
                    !line.contains(&plural),
                    "KNOWN-ISSUES.md lists '{plural}' among the types with admin \
                     screens, and this audit says it is import-only: {line}"
                );
            }
        }
    }
}
