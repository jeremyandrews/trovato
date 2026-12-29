#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B366: a permission belongs to the plugin that declared it first, and stays
//! its own until an uninstall takes it from every role.
//!
//! Each test starts real servers on a database of its own, with plugins it
//! writes itself: a manifest and a module whose `tap_perm` answers a list.
//! What a plugin logs is tested beside `host/logging.rs`, and who called a
//! function in `e2e_invocation_test.rs`.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::Request;
use common::{TestApp, run_test};
use serde_json::json;
use trovato_kernel::content::type_permissions::names_for_type;
use trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID;
use trovato_kernel::plugin::permission_registry::{PluginPermissionRegistry, load_all, persist};
use trovato_kernel::plugin::shipped_permissions::SHIPPED_PERMISSIONS;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime, lifecycle, status};
use trovato_kernel::state::AppState;
use trovato_kernel::tap::{RequestState, TapDispatcher, TapRegistry, UserContext};
use trovato_test_utils::ScratchDb;

/// A plugins directory for the bundled plugins, one for a site's, and a
/// migrated database.
struct Site {
    db: Option<ScratchDb>,
    _root: tempfile::TempDir,
    bundled: PathBuf,
    own: PathBuf,
    /// The templates a start asks for, and no others: these tests start about
    /// thirty servers and render no page of theirs, and reading every template
    /// and static file was most of each start.
    templates: PathBuf,
    /// An empty directory.
    statics: PathBuf,
}

impl Drop for Site {
    /// Each `DROP DATABASE` waits for the pages of its neighbours' copies, so
    /// the copies go together, when the process exits.
    fn drop(&mut self) {
        if let Some(db) = self.db.take() {
            db.drop_at_exit();
        }
    }
}

/// A module whose `tap_perm` answers `permissions`, or traps when `None`.
fn module(permissions: Option<&[&str]>) -> String {
    let body = match permissions {
        None => "unreachable".to_string(),
        Some(names) => {
            let list: Vec<_> = names
                .iter()
                .map(|name| json!({ "name": name, "description": "from a test" }))
                .collect();
            let text = serde_json::to_string(&list).unwrap();
            let bytes: String = text.bytes().map(|b| format!("\\{b:02x}")).collect();
            return format!(
                r#"(module (memory (export "memory") 2)
                     (data (i32.const 2048) "{bytes}")
                     (func (export "tap_perm") (param i32 i32) (result i64)
                       (i64.or (i64.shl (i64.const 2048) (i64.const 32)) (i64.const {}))))"#,
                text.len()
            );
        }
    };
    format!(
        r#"(module (memory (export "memory") 2)
             (func (export "tap_perm") (param i32 i32) (result i64) {body}))"#
    )
}

fn write(root: &Path, name: &str, weight: i32, implements: &str, wat: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{name}.info.toml")),
        format!(
            "name = \"{name}\"\ndescription = \"attribution probe\"\nversion = \"1.0.0\"\n\
             default_enabled = true\n[taps]\nimplements = [{implements}]\nweight = {weight}\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("{name}.wasm")), wat).unwrap();
}

impl Site {
    fn db(&self) -> &ScratchDb {
        self.db.as_ref().expect("taken only as the site is dropped")
    }

    async fn new(label: &str) -> Self {
        trovato_kernel::tls::install_crypto_provider();
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let (bundled, own) = (base.join("bundled"), base.join("own"));
        std::fs::create_dir_all(&bundled).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        let (templates, statics) = (base.join("templates"), base.join("static"));
        std::fs::create_dir_all(templates.join("pb")).unwrap();
        std::fs::create_dir_all(&statics).unwrap();
        for file in std::fs::read_dir(common::project_root().join("templates/pb")).unwrap() {
            let file = file.unwrap();
            std::fs::copy(file.path(), templates.join("pb").join(file.file_name())).unwrap();
        }
        Self {
            db: Some(common::migrated_db::migrated_scratch_file_copy(label).await),
            _root: root,
            bundled,
            own,
            templates,
            statics,
        }
    }

    /// A plugin of the site's that declares `permissions`. A lower `weight`
    /// answers the kernel earlier.
    fn plugin(&self, name: &str, weight: i32, permissions: &[&str]) {
        write(
            &self.own,
            name,
            weight,
            "\"tap_perm\"",
            &module(Some(permissions)),
        );
    }

    fn configure(&self, config: &mut trovato_kernel::config::Config) {
        config.database_url = self.db().url();
        config.plugins_dirs = vec![self.bundled.clone(), self.own.clone()];
        config.database_max_connections = 5;
    }

    /// Start a server, as an upgrade or a restart does.
    async fn start(&self) -> AppState {
        let mut config = trovato_kernel::config::Config::from_env().expect("config");
        config.templates_dirs = vec![self.templates.clone()];
        config.runtime.static_dirs = vec![self.statics.clone()];
        self.configure(&mut config);
        AppState::new(&config).await.expect("the server starts")
    }

    /// The plugin a permission belongs to, as stored.
    async fn owner(&self, permission: &str) -> Option<String> {
        load_all(self.db().pool())
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.name == permission)
            .map(|p| p.plugin)
    }

    async fn grant(&self, role: uuid::Uuid, permission: &str) {
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
            .bind(role)
            .bind(permission)
            .execute(self.db().pool())
            .await
            .unwrap();
    }

    /// Whether the role every signed in account holds has `permission`.
    async fn granted(&self, permission: &str) -> bool {
        self.held_by(AUTHENTICATED_ROLE_ID, permission).await
    }

    async fn held_by(&self, role: uuid::Uuid, permission: &str) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM role_permissions WHERE role_id = $1 AND permission = $2)",
        )
        .bind(role)
        .bind(permission)
        .fetch_one(self.db().pool())
        .await
        .unwrap()
    }
}

/// Why `plugin` was refused `permission` when the server started.
fn refusal(state: &AppState, plugin: &str, permission: &str) -> Option<String> {
    state
        .plugin_permissions()
        .rejections()
        .iter()
        .find(|r| r.plugin == plugin && r.name == permission)
        .map(|r| r.reason.clone())
}

/// A later plugin gets the rest of what it declares and not the first one's
/// permission, however early it answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_permission_stays_with_the_plugin_that_declared_it_first() {
    let site = Site::new("b366p_first").await;
    site.plugin("ledger", 0, &["approve payments"]);
    let state = site.start().await;
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("ledger")
    );
    site.grant(AUTHENTICATED_ROLE_ID, "approve payments").await;
    drop(state);

    site.plugin("a_taker", -100, &["approve payments", "take notes"]);
    let state = site.start().await;
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("ledger")
    );
    assert_eq!(site.owner("take notes").await.as_deref(), Some("a_taker"));
    let why = refusal(&state, "a_taker", "approve payments").expect("refused");
    assert!(why.contains("belongs to ledger"), "{why}");
    assert!(
        why.contains("plugin uninstall ledger"),
        "says what to do: {why}"
    );
    assert_eq!(refusal(&state, "ledger", "approve payments"), None);
    let shown = state.plugin_permissions().permissions();
    assert!(
        shown
            .iter()
            .any(|p| p.name == "approve payments" && p.plugin == "ledger"),
        "the running server agrees: {shown:?}"
    );
    assert!(site.granted("approve payments").await);
}

/// The owner is disabled, then gone from the disk: the permission is still its
/// own, and its own again when it comes back.
#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_or_removed_owner_keeps_its_permission() {
    let site = Site::new("b366p_gone").await;
    site.plugin("ledger", 0, &["approve payments"]);
    let state = site.start().await;
    site.grant(AUTHENTICATED_ROLE_ID, "approve payments").await;
    lifecycle::disable(&state, "ledger")
        .await
        .expect("disables");
    drop(state);

    site.plugin("a_taker", -100, &["approve payments"]);
    let state = site.start().await;
    assert!(refusal(&state, "a_taker", "approve payments").is_some());
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("ledger")
    );
    drop(state);

    std::fs::remove_dir_all(site.own.join("ledger")).unwrap();
    let state = site.start().await;
    assert!(refusal(&state, "a_taker", "approve payments").is_some());
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("ledger")
    );
    drop(state);

    site.plugin("ledger", 0, &["approve payments"]);
    status::set_status(site.db().pool(), "ledger", status::STATUS_ENABLED)
        .await
        .unwrap();
    let state = site.start().await;
    assert_eq!(refusal(&state, "ledger", "approve payments"), None);
    assert!(refusal(&state, "a_taker", "approve payments").is_some());
}

/// A permission its owner no longer declares stays its own while a role holds
/// it, whether the owner declares others, none, or has dropped the tap. Once
/// no role holds it, it is anyone's.
#[tokio::test(flavor = "multi_thread")]
async fn a_permission_no_longer_declared_is_kept_while_a_role_holds_it() {
    let site = Site::new("b366p_dropped").await;
    site.plugin("ledger", 0, &["approve payments", "see payments"]);
    drop(site.start().await);
    site.grant(AUTHENTICATED_ROLE_ID, "approve payments").await;
    site.plugin("a_taker", -100, &["approve payments"]);

    let others: [(&str, &str); 3] = [
        ("\"tap_perm\"", &module(Some(&["see payments"]))),
        ("\"tap_perm\"", &module(Some(&[]))),
        ("", r#"(module (memory (export "memory") 1))"#),
    ];
    for (implements, wat) in others {
        write(&site.own, "ledger", 0, implements, wat);
        let state = site.start().await;
        assert!(
            refusal(&state, "a_taker", "approve payments").is_some(),
            "{implements}"
        );
        assert_eq!(
            site.owner("approve payments").await.as_deref(),
            Some("ledger"),
            "{implements}"
        );
    }
    assert_eq!(
        site.owner("see payments").await,
        None,
        "one no role holds goes with its declaration"
    );

    sqlx::query("DELETE FROM role_permissions WHERE permission = 'approve payments'")
        .execute(site.db().pool())
        .await
        .unwrap();
    let state = site.start().await;
    assert_eq!(refusal(&state, "a_taker", "approve payments"), None);
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("a_taker")
    );
}

/// A `tap_perm` that fails says nothing about what its plugin declares.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_answer_gives_nothing_away() {
    let site = Site::new("b366p_trap").await;
    site.plugin("ledger", 0, &["approve payments"]);
    drop(site.start().await);
    site.plugin("a_taker", -100, &["approve payments"]);
    write(&site.own, "ledger", 0, "\"tap_perm\"", &module(None));
    let state = site.start().await;
    assert!(refusal(&state, "a_taker", "approve payments").is_some());
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("ledger")
    );
}

/// An uninstall takes the plugin's permissions from every role, a site's own
/// role included, and nobody else's; then the name is free, without a grant.
#[tokio::test(flavor = "multi_thread")]
async fn an_uninstall_takes_the_grants_and_frees_the_name() {
    let site = Site::new("b366p_uninstall").await;
    site.plugin("ledger", 0, &["approve payments"]);
    site.plugin("other", 0, &["do other things"]);
    let state = site.start().await;
    let hosted = trovato_kernel::models::tenant::Tenant::create(site.db().pool(), "One", "one")
        .await
        .unwrap();
    let role: uuid::Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 LIMIT 1")
        .bind(hosted.id)
        .fetch_one(site.db().pool())
        .await
        .unwrap();
    site.grant(role, "approve payments").await;
    for permission in ["approve payments", "do other things"] {
        site.grant(AUTHENTICATED_ROLE_ID, permission).await;
    }
    lifecycle::disable(&state, "ledger")
        .await
        .expect("disables");
    assert!(
        site.granted("approve payments").await,
        "disabling takes nothing"
    );
    let done = lifecycle::uninstall(&state, "ledger")
        .await
        .expect("uninstalls");
    assert!(done.changed);
    assert!(!site.granted("approve payments").await);
    assert!(!site.held_by(role, "approve payments").await);
    assert!(site.granted("do other things").await);
    assert_eq!(site.owner("approve payments").await, None);
    drop(state);

    site.plugin("a_taker", -100, &["approve payments"]);
    let state = site.start().await;
    assert_eq!(refusal(&state, "a_taker", "approve payments"), None);
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("a_taker")
    );
    assert!(
        !site.granted("approve payments").await,
        "no grant came back"
    );
}

/// A grant saved by a request that was under way when the plugin was
/// uninstalled does not come with the name to another plugin.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_grant_does_not_come_with_the_name() {
    let site = Site::new("b366p_late").await;
    site.plugin("ledger", 0, &["approve payments"]);
    let state = site.start().await;
    lifecycle::disable(&state, "ledger")
        .await
        .expect("disables");
    lifecycle::uninstall(&state, "ledger")
        .await
        .expect("uninstalls");
    site.grant(AUTHENTICATED_ROLE_ID, "approve payments").await;
    drop(state);
    site.plugin("a_taker", 0, &["approve payments"]);
    let state = site.start().await;
    assert_eq!(refusal(&state, "a_taker", "approve payments"), None);
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("a_taker")
    );
    assert!(!site.granted("approve payments").await);
}

/// Enabled again on a server that never stopped, the plugin has its names
/// again, and no role has a grant back. A grant its own migration makes before
/// the next start stays.
#[tokio::test(flavor = "multi_thread")]
async fn an_enable_after_an_uninstall_stores_the_permissions_again() {
    let site = Site::new("b366p_enable").await;
    site.plugin("ledger", 0, &["approve payments"]);
    let state = site.start().await;
    site.grant(AUTHENTICATED_ROLE_ID, "approve payments").await;
    lifecycle::disable(&state, "ledger")
        .await
        .expect("disables");
    lifecycle::uninstall(&state, "ledger")
        .await
        .expect("uninstalls");
    assert_eq!(site.owner("approve payments").await, None);
    lifecycle::enable(&state, "ledger").await.expect("enables");
    assert_eq!(
        site.owner("approve payments").await.as_deref(),
        Some("ledger")
    );
    assert!(!site.granted("approve payments").await);
    site.grant(AUTHENTICATED_ROLE_ID, "approve payments").await;
    drop(state);
    drop(site.start().await);
    assert!(site.granted("approve payments").await);
}

/// The `system` roles keep a shipped plugin's permission: only a migration of
/// another shipped plugin grants them one (the spam check moderates comments),
/// and it does not run again.
#[tokio::test(flavor = "multi_thread")]
async fn the_system_roles_keep_a_shipped_plugins_permission() {
    let site = Site::new("b366p_system").await;
    let system: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM roles WHERE machine_name = 'system' AND tenant_id IS NULL",
    )
    .fetch_one(site.db().pool())
    .await
    .unwrap();
    write(
        &site.bundled,
        "trovato_comments",
        0,
        "\"tap_perm\"",
        &module(Some(&["administer comments"])),
    );
    let state = site.start().await;
    for role in [system, AUTHENTICATED_ROLE_ID] {
        site.grant(role, "administer comments").await;
    }
    lifecycle::disable(&state, "trovato_comments")
        .await
        .expect("disables");
    lifecycle::uninstall(&state, "trovato_comments")
        .await
        .expect("uninstalls");
    assert!(site.held_by(system, "administer comments").await);
    assert!(!site.granted("administer comments").await);
}

/// On the very start that brings a plugin's content type, the permissions of
/// the type are that plugin's, not an earlier answering one's.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_types_permissions_are_the_plugins_that_brings_it() {
    let site = Site::new("b366p_newtype").await;
    let types = json!([{
        "machine_name": "recipe", "label": "Recipe", "description": "", "fields": []
    }])
    .to_string();
    let bytes: String = types.bytes().map(|b| format!("\\{b:02x}")).collect();
    let wat = module(Some(&["edit recipe content"])).replacen(
        "(func (export \"tap_perm\")",
        &format!(
            r#"(data (i32.const 8192) "{bytes}")
               (func (export "tap_item_info") (param i32 i32) (result i64)
                 (i64.or (i64.shl (i64.const 8192) (i64.const 32)) (i64.const {})))
               (func (export "tap_perm")"#,
            types.len()
        ),
        1,
    );
    write(
        &site.own,
        "cookbook",
        0,
        "\"tap_perm\", \"tap_item_info\"",
        &wat,
    );
    site.plugin("a_taker", -100, &["edit recipe content", "edit any recipe"]);
    let state = site.start().await;
    assert_eq!(
        site.owner("edit recipe content").await.as_deref(),
        Some("cookbook")
    );
    for permission in ["edit recipe content", "edit any recipe"] {
        assert!(
            refusal(&state, "a_taker", permission).is_some(),
            "{permission}"
        );
    }
}

/// A deleted vote kind leaves no grant for whatever has the name next.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_vote_kind_leaves_no_grant() {
    let site = Site::new("b366p_votes").await;
    sqlx::query("INSERT INTO vote_kind (name, config, changed) VALUES ('taste', '{}', 1)")
        .execute(site.db().pool())
        .await
        .unwrap();
    for permission in ["vote taste", "view taste results"] {
        site.grant(AUTHENTICATED_ROLE_ID, permission).await;
    }
    assert!(
        trovato_kernel::votes::kinds::delete(site.db().pool(), "taste")
            .await
            .unwrap()
    );
    for permission in ["vote taste", "view taste results"] {
        assert!(!site.granted(permission).await, "{permission}");
    }
}

/// A plugin uninstalled before uninstalling took grants away still has them:
/// uninstalling it again does it. So does one whose status row is gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_uninstall_is_finished_by_another() {
    let site = Site::new("b366p_again").await;
    let state = site.start().await;
    for (plugin, permission, row) in [
        ("ledger", "approve payments", true),
        ("gone", "do gone things", false),
    ] {
        sqlx::query("INSERT INTO plugin_permission (name, plugin) VALUES ($1, $2)")
            .bind(permission)
            .bind(plugin)
            .execute(site.db().pool())
            .await
            .unwrap();
        site.grant(AUTHENTICATED_ROLE_ID, permission).await;
        if row {
            sqlx::query(
                "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
                 VALUES ($1, 0, '1.0.0', 1, 1)",
            )
            .bind(plugin)
            .execute(site.db().pool())
            .await
            .unwrap();
        }
        lifecycle::uninstall(&state, plugin)
            .await
            .expect("uninstalls");
        assert!(!site.granted(permission).await, "{plugin}");
        assert_eq!(site.owner(permission).await, None, "{plugin}");
    }
    assert!(lifecycle::uninstall(&state, "gone").await.is_err());
}

/// Uninstalling a plugin never takes a permission the kernel gives meaning:
/// one it once declared and the kernel has now, or one of a content type that
/// is still there.
#[tokio::test(flavor = "multi_thread")]
async fn an_uninstall_leaves_the_kernels_permissions() {
    let site = Site::new("b366p_kernel").await;
    site.plugin("ledger", 0, &["approve payments"]);
    let state = site.start().await;
    let kernels = [
        "administer categories",
        "edit page content",
        "edit any page",
    ];
    for permission in kernels {
        sqlx::query("INSERT INTO plugin_permission (name, plugin) VALUES ($1, 'ledger')")
            .bind(permission)
            .execute(site.db().pool())
            .await
            .unwrap();
        site.grant(AUTHENTICATED_ROLE_ID, permission).await;
    }
    lifecycle::disable(&state, "ledger")
        .await
        .expect("disables");
    lifecycle::uninstall(&state, "ledger")
        .await
        .expect("uninstalls");
    for permission in kernels {
        assert!(site.granted(permission).await, "{permission}");
        assert_eq!(site.owner(permission).await, None, "{permission}");
    }
    drop(state);
    // Nor does the plugin of the type, describing it later, cost a role one.
    sqlx::query("UPDATE item_type SET plugin = 'pages' WHERE type = 'page'")
        .execute(site.db().pool())
        .await
        .unwrap();
    site.plugin("pages", 0, &["edit page content"]);
    drop(site.start().await);
    assert_eq!(
        site.owner("edit page content").await.as_deref(),
        Some("pages")
    );
    assert!(site.granted("edit page content").await);
}

/// The kernel's permissions are no plugin's: its own list, and the ones it
/// makes for another's content type and for a text format. A type the plugin
/// itself added is its own to describe.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_never_gets_a_permission_of_the_kernels() {
    let site = Site::new("b366p_types").await;
    sqlx::query(
        "INSERT INTO item_type (type, label, description, plugin, settings) \
         VALUES ('invoice', 'Invoice', '', 'ledger', '{}')",
    )
    .execute(site.db().pool())
    .await
    .unwrap();
    let kernels = [
        "administer users",
        "use editorial transition publish",
        "edit page content",
        "edit own page",
        "view field page secret",
        "use full_html",
        "view any content",
        "edit any page",
        "delete any comment",
        "view own profile",
    ];
    let mut declared = kernels.to_vec();
    declared.push("edit invoice content");
    site.plugin("ledger", 0, &declared);
    site.plugin("later", 0, &["delete invoice content"]);
    let state = site.start().await;
    for permission in kernels {
        assert!(
            refusal(&state, "ledger", permission).is_some(),
            "{permission}"
        );
        assert_eq!(site.owner(permission).await, None, "{permission}");
        assert!(
            state.plugin_permissions().may_ask_for("ledger", permission)
                || permission.contains(" transition "),
            "a tool of its may still need {permission}"
        );
    }
    assert!(
        !state
            .plugin_permissions()
            .may_ask_for("later", "administer books")
    );
    assert_eq!(
        site.owner("edit invoice content").await.as_deref(),
        Some("ledger")
    );
    assert!(refusal(&state, "later", "delete invoice content").is_some());
    drop(state);
    site.plugin("later", 0, &["edit invoice content"]);
    let why = refusal(&site.start().await, "later", "edit invoice content").expect("refused");
    assert!(why.contains("belongs to ledger"), "{why}");
    assert!(!why.contains("uninstall"), "that would not free it: {why}");
}

/// A permission of a plugin that ships with Trovato is that plugin's before it
/// has ever run: roles are seeded with some, and it may be enabled later.
#[tokio::test(flavor = "multi_thread")]
async fn a_shipped_plugins_permission_is_never_anothers() {
    let site = Site::new("b366p_shipped").await;
    site.grant(AUTHENTICATED_ROLE_ID, "post comments").await;
    site.plugin("a_taker", -100, &["post comments"]);
    let state = site.start().await;
    let why = refusal(&state, "a_taker", "post comments").expect("refused");
    assert!(why.contains("belongs to trovato_comments"), "{why}");
    assert_eq!(site.owner("post comments").await, None);
    drop(state);

    write(
        &site.bundled,
        "trovato_comments",
        0,
        "\"tap_perm\"",
        &module(Some(&["post comments"])),
    );
    let state = site.start().await;
    assert_eq!(refusal(&state, "trovato_comments", "post comments"), None);
    assert_eq!(
        site.owner("post comments").await.as_deref(),
        Some("trovato_comments")
    );
}

/// Two servers that start at once, each with another plugin declaring one
/// name, agree on one owner and refuse the other.
#[tokio::test(flavor = "multi_thread")]
async fn two_servers_starting_at_once_agree_on_the_owner() {
    let site = Site::new("b366p_two").await;
    for round in 0..10 {
        let permission = format!("race {round}");
        let declare = |plugin: &str| {
            PluginPermissionRegistry::from_tap_results(vec![(
                plugin.to_string(),
                json!([{ "name": permission, "description": "" }]).to_string(),
            )])
        };
        let (one, two) = (declare("one"), declare("two"));
        let (a, b) = tokio::join!(
            persist(site.db().pool(), &one),
            persist(site.db().pool(), &two)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        let first = site.owner(&permission).await.expect("one owns it");
        let won: Vec<&str> = [&a, &b]
            .iter()
            .flat_map(|r| r.permissions())
            .map(|p| p.plugin.as_str())
            .collect();
        assert_eq!(won, [first.as_str()], "one server was told it has it");
        assert_eq!(a.rejections().len() + b.rejections().len(), 1);
        // Starting again in either order changes nothing.
        for again in [&two, &one, &two] {
            persist(site.db().pool(), again).await.unwrap();
        }
        assert_eq!(site.owner(&permission).await, Some(first), "{permission}");
    }
}

/// The plugin page says which plugin was refused what, and what to do.
#[test]
fn the_plugin_page_shows_a_refused_permission() {
    run_test(async {
        let site = Site::new("b366p_page").await;
        site.plugin("ledger", 0, &["approve payments"]);
        drop(site.start().await);
        site.plugin("a_taker", -100, &["approve payments"]);
        let app = TestApp::with_config(|config| site.configure(config)).await;
        let cookies = app
            .create_and_login_admin("b366admin", "long enough password", "b366@example.com")
            .await;
        let response = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let page = String::from_utf8_lossy(&body).into_owned();
        let from = page
            .find("id=\"plugin-dropped\"")
            .unwrap_or_else(|| panic!("no list of refused declarations: {page}"));
        let list = &page[from..];
        let list = &list[..list.find("</table>").unwrap()];
        for said in [
            "a_taker",
            "permission approve payments",
            "belongs to ledger",
        ] {
            assert!(list.contains(said), "{said}: {list}");
        }
    });
}

/// Every permission a shipped plugin declares is registered as its own on a
/// new site, all of them enabled at once, and the kernel's own list of who
/// ships what is what they declare.
#[tokio::test(flavor = "multi_thread")]
async fn every_shipped_plugin_gets_every_permission_it_declares() {
    let site = Site::new("b366p_all").await;
    let plugins = common::project_root().join("plugins");
    let enabled: std::collections::HashSet<String> = std::fs::read_dir(&plugins)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("trovato_"))
        .collect();
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
    runtime.load_enabled(&[plugins], &enabled).await.unwrap();
    assert_eq!(
        runtime.plugin_count(),
        enabled.len(),
        "build the plugins first: {:?}",
        runtime.load_errors()
    );
    let runtime = std::sync::Arc::new(runtime);
    let registry = std::sync::Arc::new(TapRegistry::from_plugins(&runtime));
    let answers: Vec<(String, String)> = TapDispatcher::new(runtime, registry)
        .dispatch(
            "tap_perm",
            "{}",
            RequestState::without_services(UserContext::anonymous()),
        )
        .await
        .into_iter()
        .map(|r| (r.plugin_name, r.output))
        .collect();
    assert!(answers.len() > 25, "{}", answers.len());
    persist(
        site.db().pool(),
        &PluginPermissionRegistry::from_tap_results(answers.clone()),
    )
    .await
    .unwrap();
    let stored = load_all(site.db().pool()).await.unwrap();
    let mut unmet: std::collections::BTreeSet<(String, String)> = SHIPPED_PERMISSIONS
        .iter()
        .flat_map(|(plugin, names)| {
            names
                .iter()
                .map(move |name| (plugin.to_string(), name.to_string()))
        })
        .collect();
    // The kernel makes these for the content types the two plugins add.
    let of_types: Vec<String> = ["blog", "landing_page"]
        .iter()
        .flat_map(|t| names_for_type(t))
        .collect();
    for (plugin, output) in answers {
        let declared: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
        for permission in declared {
            let name = permission["name"].as_str().unwrap();
            if trovato_kernel::models::role::KERNEL_PERMISSIONS.contains(&name) {
                continue;
            }
            assert!(
                stored.iter().any(|p| p.name == name && p.plugin == plugin),
                "{plugin} lost {name}"
            );
            let listed = unmet.remove(&(plugin.clone(), name.to_string()));
            assert!(
                listed || of_types.iter().any(|t| t == name),
                "{plugin} declares {name}: add it to plugin/shipped_permissions.rs"
            );
        }
    }
    assert!(unmet.is_empty(), "listed and not declared: {unmet:?}");
}
