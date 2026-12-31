//! A site of a test's own whose fields a plugin guards, shared by the
//! `field_guard_*` targets through `#[path]`.
//!
//! The guard is a module the test writes: it denies one field and has no
//! opinion on the rest. The site's variable `plugin.<guard>.mode` makes it trap
//! (`trap`), loop until it is cut off (`spin`), say something that is no answer
//! (`junk`), trap when it is asked about [`ZZ_TYPE`] alone (`zz`) or about somebody
//! who is not signed in (`anonymous`) instead, and a test breaks the files on the disk to keep it from loading.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::tap::UserContext;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

use super::common::{self, TestApp};

/// The plugin that guards the field.
pub const GUARD: &str = "field_guard";
/// The type of the site's content.
pub const TYPE: &str = "guarded_note";
/// Another type, with the same fields ([`Site::add_type`]): its name holds the
/// only `z` of what the guard is asked.
pub const ZZ_TYPE: &str = "zz_note";
/// The field the guard denies.
pub const PRIVATE: &str = "private_note";
/// A field the guard says nothing about.
pub const PUBLIC: &str = "public_note";
/// The field a feed and a summary are made of. The guard says nothing about it.
pub const BODY: &str = "body";
/// What the private field holds: it must never reach a visitor.
pub const SECRET: &str = "Zyzzyvasecret";
/// What the public field and the body hold.
pub const OPEN: &str = "Quokkaopen";

/// The guard's module.
pub fn guard_wat() -> String {
    let answer = json!({ "decisions": { PRIVATE: "Deny" } }).to_string();
    let bytes: String = answer.bytes().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (import "trovato:kernel/variables" "get"
    (func $get (param i32 i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 3)
  (data (i32.const 70000) "mode")
  (data (i32.const 70010) "ok")
  (data (i32.const 71000) "{bytes}")
  (func (export "tap_field_access") (param $at i32) (param $len i32) (result i64)
    (drop (call $get (i32.const 70000) (i32.const 4) (i32.const 70010) (i32.const 2)
      (i32.const 72000) (i32.const 64)))
    (if (i32.eq (i32.load8_u (i32.const 72000)) (i32.const 116)) (then unreachable))
    (if (i32.eq (i32.load8_u (i32.const 72000)) (i32.const 115)) (then (loop $on (br $on))))
    (if (i32.eq (i32.load8_u (i32.const 72000)) (i32.const 106))
      (then (return (i64.or (i64.shl (i64.const 70000) (i64.const 32)) (i64.const 4)))))
    (if (i32.eq (i32.load8_u (i32.const 72000)) (i32.const 122))
      (then (block $read (loop $next
        (br_if $read (i32.eqz (local.get $len)))
        (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 122)) (then unreachable))
        (local.set $at (i32.add (local.get $at) (i32.const 1)))
        (local.set $len (i32.sub (local.get $len) (i32.const 1)))
        (br $next)))))
    ;; `:f` is in `"authenticated":false` alone.
    (if (i32.eq (i32.load8_u (i32.const 72000)) (i32.const 97))
      (then (block $asked (loop $next
        (br_if $asked (i32.lt_s (local.get $len) (i32.const 2)))
        (if (i32.eq (i32.load16_u (local.get $at)) (i32.const 26170)) (then unreachable))
        (local.set $at (i32.add (local.get $at) (i32.const 1)))
        (local.set $len (i32.sub (local.get $len) (i32.const 1)))
        (br $next)))))
    (i64.or (i64.shl (i64.const 71000) (i64.const 32)) (i64.const {len}))))"#,
        len = answer.len()
    )
}

/// A manifest implementing `taps`, with `more` after it.
pub fn manifest(name: &str, taps: &str, more: &str) -> String {
    format!(
        "name = \"{name}\"\ndescription = \"a field guard\"\nversion = \"1.0.0\"\n\
         default_enabled = false\n{more}\n[taps]\nimplements = [{taps}]\n\
         [capabilities]\nhost_interfaces = [\"variables\"]\n"
    )
}

/// A database and a plugins directory of the test's own.
pub struct Site {
    db: Option<ScratchDb>,
    _root: tempfile::TempDir,
    /// `PLUGINS_DIR`.
    pub plugins: PathBuf,
    /// The connections of the server started last.
    running: std::sync::Mutex<Option<sqlx::PgPool>>,
}

impl Drop for Site {
    /// The copies go together when the process exits
    /// (`ScratchDb::drop_at_exit`).
    fn drop(&mut self) {
        if let Some(db) = self.db.take() {
            db.drop_at_exit();
        }
    }
}

impl Site {
    /// A site with the guard on the disk, whole, and enabled.
    pub async fn guarded(label: &str) -> Self {
        let site = Self::bare(label).await;
        site.write_guard();
        site.enable(GUARD).await;
        site
    }

    /// A site with no plugin.
    pub async fn bare(label: &str) -> Self {
        trovato_kernel::tls::install_crypto_provider();
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().canonicalize().unwrap().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        let db = common::migrated_db::migrated_scratch_file_copy(label).await;
        let site = Self {
            db: Some(db),
            _root: root,
            plugins,
            running: std::sync::Mutex::new(None),
        };
        site.add_type(TYPE, json!({})).await;
        site
    }

    /// Make a content type with the three fields and `settings`.
    pub async fn add_type(&self, name: &str, mut settings: serde_json::Value) {
        settings["fields"] = json!([
            { "field_name": PRIVATE, "field_type": { "Text": { "max_length": null } },
              "label": "Private note", "required": false, "cardinality": 1, "settings": {} },
            { "field_name": PUBLIC, "field_type": { "Text": { "max_length": null } },
              "label": "Public note", "required": false, "cardinality": 1, "settings": {} },
            { "field_name": BODY, "field_type": "TextLong",
              "label": "Body", "required": false, "cardinality": 1, "settings": {} },
        ]);
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, plugin, settings) \
             VALUES ($1, 'Guarded note', '', TRUE, 'core', $2)",
        )
        .bind(name)
        .bind(settings)
        .execute(self.pool())
        .await
        .expect("make the type");
    }

    pub fn pool(&self) -> &sqlx::PgPool {
        self.db.as_ref().expect("taken only on drop").pool()
    }

    pub fn url(&self) -> String {
        self.db.as_ref().expect("taken only on drop").url()
    }

    /// Put the guard's files on the disk, whole.
    pub fn write_guard(&self) {
        self.write(
            GUARD,
            &manifest(GUARD, "\"tap_field_access\"", ""),
            &guard_wat(),
        );
    }

    /// Put a plugin's two files on the disk, in place of whatever was there.
    pub fn write(&self, name: &str, manifest: &str, module: &str) {
        let dir = self.plugins.join(name);
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.info.toml")), manifest).unwrap();
        std::fs::write(dir.join(format!("{name}.wasm")), module).unwrap();
    }

    /// The path of one of the guard's files.
    pub fn guard_file(&self, extension: &str) -> PathBuf {
        self.plugins
            .join(GUARD)
            .join(format!("{GUARD}.{extension}"))
    }

    pub async fn enable(&self, name: &str) {
        trovato_kernel::plugin::status::install_plugin(self.pool(), name, "1.0.0")
            .await
            .expect("enable the plugin");
    }

    /// Start a server, as a restart does: the one before it is stopped.
    pub async fn start(&self) -> TestApp {
        self.start_with(|_| {}).await
    }

    /// [`Self::start`] with more of the configuration set.
    pub async fn start_with(
        &self,
        customize: impl FnOnce(&mut trovato_kernel::config::Config),
    ) -> TestApp {
        // Each server reserves address space for its whole plugin pool, 4 GiB an
        // instance, and keeps it for the life of the process. These tests start
        // dozens and run a plugin or two in each: a small pool is enough.
        trovato_test_utils::env::set_env_default("PLUGIN_MAX_INSTANCES", "50");
        // The server before this one is gone, and its background tasks would
        // hold its connections for the life of the process.
        let before = self.running.lock().unwrap().take();
        if let Some(before) = before {
            before.close().await;
        }
        let (url, plugins) = (self.url(), self.plugins.clone());
        let app = Box::pin(TestApp::with_config(move |config| {
            config.database_url = url;
            config.plugins_dirs = vec![plugins];
            config.database_max_connections = 5;
            customize(config);
        }))
        .await;
        *self.running.lock().unwrap() = Some(app.db.clone());
        let pool = app.db.clone();
        common::defer_cleanup(move || async move { pool.close().await });
        app
    }

    /// Make the guard answer (`ok`) or fail to: the module's docs name the ways.
    pub async fn guard_mode(&self, mode: &str) {
        SiteConfig::set(self.pool(), &format!("plugin.{GUARD}.mode"), json!(mode))
            .await
            .expect("set the guard's mode");
    }
}

/// An administrator.
pub fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A signed in member who may read content and edit any.
pub fn member() -> UserContext {
    UserContext::authenticated(
        Uuid::now_v7(),
        vec!["access content".to_string(), "edit any content".to_string()],
    )
}

/// A visitor who may read content.
pub fn visitor() -> UserContext {
    let mut visitor = UserContext::anonymous();
    visitor.permissions = vec!["access content".to_string()];
    visitor
}

/// A published note holding both values.
pub async fn make_note(app: &TestApp, title: &str) -> Uuid {
    make_item(app, TYPE, title).await
}

/// [`make_note`] of another type.
pub async fn make_item(app: &TestApp, item_type: &str, title: &str) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(1),
                sticky: Some(0),
                fields: Some(json!({
                    PRIVATE: { "value": SECRET },
                    PUBLIC: { "value": OPEN },
                    BODY: { "value": OPEN, "format": "plain_text" },
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("make the note")
        .id
}

/// Which of the two fields `user` may `operation`: (private, public).
pub async fn may(app: &TestApp, user: &UserContext, operation: &str) -> (bool, bool) {
    let names = [PRIVATE.to_string(), PUBLIC.to_string()];
    let decisions = app
        .state
        .items()
        .field_access_decisions(user, TYPE, &names, operation)
        .await;
    (decisions[PRIVATE], decisions[PUBLIC])
}

/// The body of a page, as `cookies`' owner (nobody, when empty) gets it.
pub async fn get(app: &TestApp, path: &str, cookies: &str) -> (u16, String) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = if cookies.is_empty() {
        app.request(request).await
    } else {
        app.request_with_cookies(request, cookies).await
    };
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}
