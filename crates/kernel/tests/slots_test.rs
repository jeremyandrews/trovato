#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Choosing and guarding provider slots (B315, `docs/design/slots.md`).
//!
//! The operator's choice is checked when the server starts and guards the
//! plugin that fills a slot against being disabled, from the admin and from the
//! CLI. Needs PostgreSQL and Redis and the plugins built by
//! `scripts/ci-build-plugins.sh`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::config::Config;
use trovato_kernel::plugin::status;
use trovato_kernel::slots::SlotChoices;
use trovato_kernel::state::AppState;

const POSTMARK: &str = "trovato_mail_postmark";

/// Tests that flip the plugin's stored status take turns, in every process on
/// the database; `mail_slot_test`, which sets the plugin's settings, takes the
/// same turn.
static STATUS_TURN: common::SiteLock = common::SiteLock::new("plugin:trovato_mail_postmark");

/// Take the turn, and keep it until this test's cleanups have run.
async fn take_turn() {
    STATUS_TURN.hold().await;
}

fn choice(value: &'static str) -> SlotChoices {
    SlotChoices::from_settings(|k| (k == "SLOT_MAIL_TRANSPORT").then(|| value.to_string())).unwrap()
}

/// Start the server's state with `slots` and return why it refused, if it did.
async fn start_with(slots: SlotChoices) -> Result<(), String> {
    start_in(slots, common::project_root().join("plugins")).await
}

/// As [`start_with`], reading plugins from `plugins_dir`.
async fn start_in(slots: SlotChoices, plugins_dir: std::path::PathBuf) -> Result<(), String> {
    trovato_test_utils::env::load_dotenv();
    let project_root = common::project_root();
    let mut config = Config::from_env().expect("config");
    config.templates_dirs = vec![project_root.join("templates")];
    config.runtime.static_dirs = vec![project_root.join("static")];
    config.plugins_dirs = vec![plugins_dir];
    config.slots = slots;
    common::ensure_database_migrated(&config.database_url).await;
    AppState::new(&config)
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

/// Make sure the plugin has a status row, stored as `enabled`, and put it back
/// to disabled (its default) afterwards.
async fn store_status(app: &TestApp, enabled: bool) {
    status::install_plugin(&app.db, POSTMARK, "0.106.0")
        .await
        .unwrap();
    status::set_status(
        &app.db,
        POSTMARK,
        if enabled {
            status::STATUS_ENABLED
        } else {
            status::STATUS_DISABLED
        },
    )
    .await
    .unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        status::set_status(&db, POSTMARK, status::STATUS_DISABLED)
            .await
            .ok();
    });
}

#[test]
fn startup_refuses_a_plugin_that_is_not_enabled() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        store_status(app, false).await;
        let why = start_with(choice("plugin:trovato_mail_postmark"))
            .await
            .unwrap_err();
        assert!(why.contains("mail.transport"), "{why}");
        assert!(why.contains("trovato_mail_postmark"), "{why}");
        assert!(why.contains("not enabled"), "{why}");
    });
}

#[test]
fn startup_refuses_a_plugin_that_is_not_installed() {
    run_test(async {
        take_turn().await;
        let why = start_with(choice("plugin:no_such_plugin_b315"))
            .await
            .unwrap_err();
        assert!(why.contains("mail.transport"), "{why}");
        assert!(why.contains("no_such_plugin_b315"), "{why}");
        assert!(why.contains("not installed"), "{why}");
    });
}

#[test]
fn startup_refuses_an_enabled_plugin_that_does_not_declare_the_slot() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_redirects").await;
        let why = start_with(choice("plugin:trovato_redirects"))
            .await
            .unwrap_err();
        assert!(why.contains("mail.transport"), "{why}");
        assert!(why.contains("trovato_redirects"), "{why}");
        assert!(why.contains("does not declare the slot"), "{why}");
    });
}

#[test]
fn startup_accepts_the_enabled_plugin_that_declares_the_slot() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        store_status(app, true).await;
        start_with(choice("plugin:trovato_mail_postmark"))
            .await
            .expect("an enabled provider that offers the slot starts");
    });
}

#[test]
fn the_cli_refuses_to_disable_the_plugin_filling_a_slot() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        store_status(app, true).await;
        // The CLI disables through the state the command loads, which
        // carries the operator's slot choices (`plugin::lifecycle`).
        let with_slot = TestApp::with_config(|c| {
            c.slots = choice("plugin:trovato_mail_postmark,builtin");
        })
        .await;
        let e = trovato_kernel::plugin::cli::cmd_plugin_disable(&with_slot.state, POSTMARK)
            .await
            .unwrap_err();
        let msg = format!("{e:#}");
        assert!(msg.contains("mail.transport"), "{msg}");
        assert!(msg.contains("SLOT_MAIL_TRANSPORT"), "{msg}");
        assert!(
            status::get_enabled_names(&app.db)
                .await
                .unwrap()
                .contains(&POSTMARK.to_string()),
            "still enabled"
        );
        // With no slot setting the same call disables it.
        trovato_kernel::plugin::cli::cmd_plugin_disable(&app.state, POSTMARK)
            .await
            .unwrap();
    });
}

#[test]
fn the_admin_refuses_to_disable_the_plugin_filling_a_slot() {
    run_test(async {
        take_turn().await;
        let shared = shared_app().await;
        store_status(shared, true).await;
        let app = TestApp::with_config(|c| {
            c.plugins_dirs = vec![common::project_root().join("plugins")];
            c.slots = SlotChoices::from_settings(|k| {
                (k == "SLOT_MAIL_TRANSPORT").then(|| "plugin:trovato_mail_postmark".to_string())
            })
            .unwrap();
        })
        .await;
        let cookies = common::owned_login(&app, "b315_admin", true).await.1;
        let page = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = String::from_utf8(
            axum::body::to_bytes(page.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let fields = common::form_fields(&html, "plugin_toggle_form");
        let response = app
            .request_with_cookies(
                Request::post("/admin/plugins/toggle")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!("{fields}&disable={POSTMARK}")))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let page = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let html = String::from_utf8(
            axum::body::to_bytes(page.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("mail.transport"), "the flash names the slot");
        assert!(html.contains("SLOT_MAIL_TRANSPORT"), "and the setting");
        assert!(
            status::get_enabled_names(&app.db)
                .await
                .unwrap()
                .contains(&POSTMARK.to_string()),
            "still enabled"
        );
    });
}

/// A chosen provider whose manifest is fine but whose module cannot be
/// compiled does not load; startup must refuse it, naming the slot and plugin.
#[test]
fn startup_refuses_a_chosen_plugin_whose_module_does_not_load() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        store_status(app, true).await;
        let dir =
            std::env::temp_dir().join(format!("b315-bad-module-{}", uuid::Uuid::now_v7().simple()));
        let cleanup_dir = dir.clone();
        defer_cleanup(move || async move {
            std::fs::remove_dir_all(cleanup_dir).ok();
        });
        let plugin = dir.join(POSTMARK);
        std::fs::create_dir_all(&plugin).unwrap();
        let src = common::project_root().join("plugins").join(POSTMARK);
        let info = format!("{POSTMARK}.info.toml");
        std::fs::copy(src.join(&info), plugin.join(&info)).unwrap();
        std::fs::write(
            plugin.join(format!("{POSTMARK}.wasm")),
            b"not a wasm module",
        )
        .unwrap();
        let why = start_in(choice("plugin:trovato_mail_postmark"), dir)
            .await
            .unwrap_err();
        assert!(why.contains("mail.transport"), "{why}");
        assert!(why.contains("trovato_mail_postmark"), "{why}");
        assert!(why.contains("did not load"), "{why}");
    });
}

// ---------------------------------------------------------------------------
// `message.send` (B318): these compile on `main` and fail there, because the
// slot is not in the registry.
// ---------------------------------------------------------------------------

#[test]
fn message_send_is_a_chain_slot_with_its_own_setting_and_tap() {
    use trovato_kernel::slots::{Mode, slot};
    let def = slot("message.send").expect("message.send is a slot");
    assert_eq!(def.mode, Mode::Chain);
    assert_eq!(def.tap, "tap_slot_message_send");
    assert_eq!(def.builtin, "builtin");
    assert_eq!(def.setting(), "SLOT_MESSAGE_SEND");
    for forbidden in ["db", "mail", "message"] {
        assert!(
            def.forbidden_interfaces.contains(&forbidden),
            "{forbidden} must be forbidden to a provider"
        );
    }
}

#[test]
fn the_message_setting_defaults_to_builtin_and_takes_a_list() {
    use trovato_kernel::slots::Provider;
    let unset = SlotChoices::from_settings(|_| None).unwrap();
    assert_eq!(unset.providers("message.send"), [Provider::Builtin]);
    let list = SlotChoices::from_settings(|k| {
        (k == "SLOT_MESSAGE_SEND").then(|| "plugin:trovato_message_twilio, builtin".to_string())
    })
    .unwrap();
    assert_eq!(
        list.providers("message.send"),
        [
            Provider::Plugin("trovato_message_twilio".into()),
            Provider::Builtin
        ]
    );
    // The mail slots are untouched by it.
    assert_eq!(list.providers("mail.transport"), [Provider::Builtin]);
}

#[test]
fn a_message_provider_may_not_declare_db_mail_or_message() {
    use trovato_kernel::slots::{ProviderFacts, check_providers};
    let choices = SlotChoices::from_settings(|k| {
        (k == "SLOT_MESSAGE_SEND").then(|| "plugin:sms".to_string())
    })
    .unwrap();
    let facts = |interfaces: &[&str]| {
        let interfaces: Vec<String> = interfaces.iter().map(|s| s.to_string()).collect();
        move |_: &str| {
            Some(ProviderFacts {
                enabled: true,
                provides: vec!["message.send".into()],
                implements: vec!["tap_slot_message_send".into()],
                host_interfaces: interfaces.clone(),
            })
        }
    };
    assert!(check_providers(&choices, facts(&["http", "logging", "variables"])).is_ok());
    for bad in ["db", "mail", "message"] {
        let e = check_providers(&choices, facts(&["http", bad])).unwrap_err();
        assert!(e.to_string().contains(bad), "{e}");
    }
}
