#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every account has a profile item (BG11 part 14): made with the account by
//! every path that makes one, on the account's site, one for each account,
//! seen by who may read profiles, listed with no content, and gone with the
//! account however it is deleted.
//!
//! The tests about one account use the shared app and accounts of their own.
//! Those that read a whole database (the backfill, `trovato generate`, an
//! account that cannot have its profile) take a scratch one.
//!
//! Requires Postgres and Redis, and the plugins of `scripts/ci-build-plugins.sh`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, CreateUser, Item, ItemType, UpdateItem};
use trovato_kernel::routes::admin_user::{CancelMethod, cancel_account};
use trovato_kernel::services::email::NewMail;
use trovato_kernel::services::tenant_service;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PASSWORD: &str = "test-password-123";
/// The permission that opens other people's profiles.
const READS: &str = "access user profiles";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A signed in person, no account behind it, holding `permissions`.
fn holding(permissions: &[&str]) -> UserContext {
    UserContext::authenticated(
        Uuid::now_v7(),
        permissions.iter().map(|p| (*p).to_string()).collect(),
    )
}

/// The account `id` itself, holding nothing.
fn owner(id: Uuid) -> UserContext {
    UserContext::authenticated(id, Vec::new())
}

fn input(name: &str) -> CreateUser {
    CreateUser {
        name: name.to_string(),
        password: PASSWORD.to_string(),
        mail: format!("{name}@example.com"),
        display_name: String::new(),
    }
}

/// Remove the account `name`, and what it wrote, when the test ends.
fn forget(app: &TestApp, name: &str) {
    let (db, name) = (app.db.clone(), name.to_string());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE author_id IN (SELECT id FROM users WHERE name = $1)",
            "DELETE FROM users WHERE name = $1",
        ] {
            let _ = sqlx::query(sql).bind(&name).execute(&db).await;
        }
    });
}

/// An active account of the test's own, made as an administrator makes one.
async fn person(app: &TestApp, prefix: &str) -> Uuid {
    let name = common::username(prefix);
    forget(app, &name);
    let made = app
        .state
        .users()
        .create(input(&name), &admin(), "admin")
        .await;
    made.expect("make an account").id
}

/// The profiles of account `id`: each with its site.
async fn profiles(db: &PgPool, id: Uuid) -> Vec<(Uuid, Uuid)> {
    sqlx::query_as("SELECT id, tenant_id FROM item WHERE author_id = $1 AND kind = 4 ORDER BY id")
        .bind(id)
        .fetch_all(db)
        .await
        .unwrap()
}

/// Account `id` has one profile, on its own site and on Live, with one version
/// that holds what the row does. Its id.
async fn one_profile(db: &PgPool, id: Uuid, what: &str) -> Uuid {
    let found = profiles(db, id).await;
    assert_eq!(found.len(), 1, "{what}: one profile, not {found:?}");
    let site: Uuid = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(found[0].1, site, "{what}: on the account's site");
    let (item_type, stage, versions, same): (String, Uuid, i64, bool) = sqlx::query_as(
        "SELECT i.type, i.stage_id, \
           (SELECT count(*) FROM item_revision WHERE item_id = i.id), \
           COALESCE(r.title = i.title AND r.fields = i.fields AND r.author_id = i.author_id \
                    AND r.tenant_id = i.tenant_id, FALSE) \
         FROM item i LEFT JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
    )
    .bind(found[0].0)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!((item_type.as_str(), stage), ("profile", LIVE_STAGE_ID));
    assert_eq!((versions, same), (1, true), "{what}: one version, current");
    found[0].0
}

async fn load(app: &TestApp, id: Uuid) -> Item {
    app.state.items().load(id).await.unwrap().expect("the item")
}

/// `fut` on the host of site `tenant`.
async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        },
        Box::pin(fut),
    )
    .await
}

/// A site made with an account of its own as the owner: the site and its
/// owner. Gone, with every row on it, when the test ends.
async fn site(app: &TestApp, prefix: &str) -> (Uuid, Uuid) {
    let machine = format!("{prefix}-{}", &Uuid::now_v7().simple().to_string()[16..]);
    let made = tenant_service::create_site_with_new_owner(
        &app.db,
        prefix,
        &machine,
        "owner",
        &format!("owner-{machine}@example.com"),
        Some("profile-items.invalid"),
        None,
        None,
    )
    .await
    .expect("make a site");
    remove_site(app, made.tenant.id);
    (made.tenant.id, made.owner_id)
}

fn remove_site(app: &TestApp, tenant: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in common::own_site::SITE_ROWS {
            let _ = sqlx::query(*sql).bind(tenant).execute(&db).await;
        }
    });
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String, String) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|l| l.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

fn change(fields: Value) -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: Some(fields),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

// =============================================================================
// Made with the account
// =============================================================================

/// The user service's three ways: registration, an administrator's form, bulk
/// creation, the installer, the command line and external login all use one.
#[test]
fn the_user_service_makes_one_profile_with_each_account() {
    run_test(async {
        let app = shared_app().await;
        let users = app.state.users();
        let who = admin();

        let name = common::username("bg11p14_created");
        forget(app, &name);
        let made = users.create(input(&name), &who, "admin").await.unwrap();
        let profile = one_profile(&app.db, made.id, "create").await;
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(profile)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(
            fields,
            json!({ "notify_email": true, "notify_site": true, "notify_push": false }),
            "the defaults, and nothing of the account"
        );
        let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(profile)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(!title.contains(&name), "no name in the item: {title}");

        let name = common::username("bg11p14_pending");
        forget(app, &name);
        let made = users
            .create_with_status(input(&name), 0, &who, "registration")
            .await
            .unwrap();
        one_profile(&app.db, made.id, "create_with_status").await;

        let mail = app.state.email().cloned().unwrap_or_else(|| mailer(app));
        let name = common::username("bg11p14_mailed");
        forget(app, &name);
        let made = users
            .create_with_status_and_mail(
                input(&name),
                0,
                &who,
                &mail,
                |_| Vec::new(),
                "registration",
            )
            .await
            .unwrap();
        one_profile(&app.db, made.id, "create_with_status_and_mail").await;

        // A message the outbox refuses, after both rows were written, takes
        // both back.
        let name = common::username("bg11p14_refused");
        let seen = std::sync::Mutex::new(None);
        let refused = users
            .create_with_status_and_mail(
                input(&name),
                0,
                &who,
                &mail,
                |user| {
                    *seen.lock().unwrap() = Some(user.id);
                    vec![NewMail::account("t", "not an address", "s", "b")]
                },
                "registration",
            )
            .await;
        assert!(refused.is_err());
        let id = seen.lock().unwrap().expect("the account was written");
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM users WHERE id = $1) \
                  + (SELECT count(*) FROM item WHERE author_id = $1)",
        )
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(left, 0, "neither the account nor its profile");
    });
}

/// A mail service over the shared database, for an app that has none.
fn mailer(app: &TestApp) -> Arc<trovato_kernel::services::email::EmailService> {
    let transport = trovato_kernel::services::mail_transport::SmtpTransport::new(
        "127.0.0.1",
        9,
        None,
        None,
        "none",
    )
    .expect("a transport nothing is sent on");
    Arc::new(trovato_kernel::services::email::EmailService::new(
        app.db.clone(),
        Arc::new(transport),
        "noreply@bg11p14.example.test".to_string(),
        "http://localhost:3000".to_string(),
        trovato_kernel::config::MailConfig::default(),
    ))
}

/// An import makes the profile with the account, a dry run neither, and an
/// import of the same record again nothing more. A deletion by import takes the
/// profile, which is not something that still points at the account.
#[test]
fn an_import_makes_the_profile_and_its_delete_removes_it() {
    run_test(async {
        let app = shared_app().await;
        let id = Uuid::now_v7();
        let name = common::username("bg11p14_import");
        forget(app, &name);
        let line = json!({ "type": "user", "id": id, "name": name,
            "mail": format!("{name}@example.com"), "created": 1_388_534_400 })
        .to_string();
        let import = |text: String, dry: bool| async move {
            trovato_kernel::import::import(&app.state, text.as_bytes(), dry).await
        };

        import(line.clone(), true).await.expect("a dry run");
        assert!(profiles(&app.db, id).await.is_empty(), "a dry run");
        import(line.clone(), false)
            .await
            .expect("import the account");
        let profile = one_profile(&app.db, id, "an import").await;
        import(line, false).await.expect("import it again");
        assert_eq!(one_profile(&app.db, id, "a second import").await, profile);

        let delete = json!({ "type": "delete", "kind": "user", "id": id }).to_string();
        import(delete, false).await.expect("delete the account");
        nothing_left(&app.db, id, profile).await;
    });
}

/// A new site's owner has a profile on that site: one made with the site, a
/// copy of an account of another site, and an account the site takes over,
/// whose profile goes with it.
#[test]
fn a_new_sites_owner_has_a_profile_on_the_site() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, made) = site(app, "bg11p14n").await;
        one_profile(&app.db, made, "an owner made with the site").await;
        assert_eq!(profiles(&app.db, made).await[0].1, tenant);

        // Free: the site takes the account, and its profile with what it holds.
        let free = person(app, "bg11p14_free").await;
        let profile = one_profile(&app.db, free, "before").await;
        let machine = format!("bg11p14a-{}", &Uuid::now_v7().simple().to_string()[16..]);
        let taken = tenant_service::create_site(&app.db, "Taken", &machine, free, None, None, None)
            .await
            .expect("make a site");
        remove_site(app, taken.tenant.id);
        assert_eq!(taken.owner_id, free, "its profile does not tie the account");
        assert_eq!(one_profile(&app.db, free, "adopted").await, profile);
        assert_eq!(profiles(&app.db, free).await[0].1, taken.tenant.id);

        // It belongs to another site now, so the next site gets a copy.
        let machine = format!("bg11p14c-{}", &Uuid::now_v7().simple().to_string()[16..]);
        let copied =
            tenant_service::create_site(&app.db, "Copied", &machine, free, None, None, None)
                .await
                .expect("make a site");
        remove_site(app, copied.tenant.id);
        assert_ne!(copied.owner_id, free);
        one_profile(&app.db, copied.owner_id, "a copied owner").await;
        assert_eq!(one_profile(&app.db, free, "the source").await, profile);
    });
}

/// `trovato generate` writes a profile with each account, its administrator's
/// too, and none for the service accounts.
#[test]
fn a_generated_site_has_a_profile_for_each_account() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_gen").await;
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('blog', 'Blog', '', true, 'Title', 'core', '{\"fields\": []}')",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let options = trovato_kernel::generate::GenerateOptions {
            items: 2,
            comments: 0,
            tags: 2,
            users: 7,
            media: 0,
            menu_links: 0,
            tiles: 0,
            seed: 14,
            batch: 5,
            parallel: 1,
        };
        trovato_kernel::generate::generate(db.pool(), &options, "bg11p14-password-0", |_| {})
            .await
            .expect("generate");
        each_person_has_one(db.pool(), 8).await;
    });
}

/// The demo's people, and the copy of each on the sites they write for.
#[test]
fn the_demo_has_a_profile_for_each_account_on_its_site() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_demo").await;
        let uploads = tempfile::tempdir().unwrap();
        let (url, dir) = (db.url(), uploads.path().to_path_buf());
        let app = TestApp::with_config(|c| {
            c.database_url = url;
            c.uploads_dir = dir;
        })
        .await;
        trovato_kernel::generate::demo::seed(
            &app.state,
            trovato_kernel::generate::demo::Demo::Themes,
            &common::project_root().join("assets/demo"),
            "bg11p14-password-0",
            None,
        )
        .await
        .expect("the demo");
        let people: i64 =
            sqlx::query_scalar("SELECT count(*) FROM users WHERE service_kind IS NULL")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(people > 10, "{people}");
        each_person_has_one(&app.db, people).await;
    });
}

/// Every account of a person in the database has one profile on its site, and
/// there are `people` of them; no service account has one.
async fn each_person_has_one(db: &PgPool, people: i64) {
    let (accounts, with_one, total): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM users WHERE service_kind IS NULL), \
           (SELECT count(*) FROM users u WHERE service_kind IS NULL AND 1 = \
             (SELECT count(*) FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
              WHERE i.author_id = u.id AND i.kind = 4 AND i.tenant_id = u.tenant_id \
                AND r.item_id = i.id AND r.tenant_id = u.tenant_id)), \
           (SELECT count(*) FROM item WHERE kind = 4)",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!((accounts, with_one, total), (people, people, people));
}

/// An account whose profile cannot be written is not written either.
#[test]
fn without_a_profile_there_is_no_account() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_atomic").await;
        // The profile type is gone, so no profile item can be written.
        sqlx::query("DELETE FROM item_type WHERE type = 'profile'")
            .execute(db.pool())
            .await
            .unwrap();
        let made = trovato_kernel::models::User::create(db.pool(), input("nobody")).await;
        assert!(made.is_err(), "made an account with no profile");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE name = 'nobody'")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(left, 0);
    });
}

/// The service accounts and the anonymous account are nobody's.
#[test]
fn service_and_anonymous_accounts_have_no_profile() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, _) = site(app, "bg11p14s").await;
        let service: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM users WHERE service_kind IS NOT NULL AND tenant_id = ANY($1)",
        )
        .bind(vec![tenant, DEFAULT_TENANT_ID])
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(service.len() >= 5, "both sites have theirs: {service:?}");
        // Asked for by name, they get none.
        sqlx::query("SELECT create_profiles($1)")
            .bind(&service)
            .execute(&app.db)
            .await
            .expect("the creation function");
        for id in service {
            assert!(profiles(&app.db, id).await.is_empty(), "{id}");
        }
    });
}

/// Every statement of the kernel and its plugins that writes an account.
///
/// **Failed here?** A new path makes an account with no profile. Make the
/// account through `UserService`, or call the database's `create_profiles` in
/// the function that writes the row, in its transaction.
#[test]
fn every_statement_that_adds_an_account_adds_its_profile() {
    /// The functions that write accounts, and how many statements each has.
    const WRITERS: &[(&str, usize)] = &[
        ("crates/kernel/src/generate.rs", 2),
        ("crates/kernel/src/generate/demo.rs", 2),
        ("crates/kernel/src/import/user.rs", 1),
        ("crates/kernel/src/models/user.rs", 1),
        ("crates/kernel/src/services/tenant_service.rs", 1),
    ];
    let root = common::project_root();
    let mut found = Vec::new();
    for dir in ["crates/kernel/src", "plugins"] {
        for file in rust_files(&root.join(dir)) {
            let text = std::fs::read_to_string(&file).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            let mut statements = 0;
            let mut rest = 0;
            while let Some(at) = insert_into_users(&code[rest..]) {
                let start = rest + at;
                statements += 1;
                // The function ends at the first line that closes one: rustfmt
                // puts a function's own brace at most four columns in.
                let body = &code[start..];
                let end = ["\n}", "\n    }\n"]
                    .iter()
                    .filter_map(|close| body.find(close))
                    .min()
                    .unwrap_or(body.len());
                assert!(
                    body[..end].contains("create_profiles")
                        || body[..end].contains("profile_kind::"),
                    "{}: an account is written with no profile:\n{}",
                    file.display(),
                    &body[..body.len().min(300)]
                );
                rest = start + 1;
            }
            if statements > 0 {
                let name = file.strip_prefix(&root).unwrap().display().to_string();
                found.push((name, statements));
            }
        }
    }
    found.sort();
    let expected: Vec<(String, usize)> = WRITERS
        .iter()
        .map(|(file, n)| ((*file).to_string(), *n))
        .collect();
    assert_eq!(found, expected, "the list of who writes accounts changed");
}

/// Where `text` first has `INSERT INTO users`, whatever the case and spacing.
fn insert_into_users(text: &str) -> Option<usize> {
    static STATEMENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)insert\s+into\s+(public\.)?"?users\b"#).unwrap()
    });
    STATEMENT.find(text).map(|m| m.start())
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
    files
}

// =============================================================================
// One for each account
// =============================================================================

#[test]
fn a_second_profile_a_second_type_and_another_author_are_refused() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_one").await;
        let profile = one_profile(&app.db, id, "the account").await;

        // A second one: written straight to the table, and asked of the kernel.
        let second = sqlx::query(
            "INSERT INTO item (id, type, title, author_id, created, changed) \
             VALUES ($1, 'profile', 'Second', $2, 0, 0)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .execute(&app.db)
        .await;
        let refused = second.expect_err("a second profile").to_string();
        assert!(refused.contains("idx_item_profile_author"), "{refused}");
        for author in [id, Uuid::nil()] {
            let asked = CreateItem {
                item_type: "profile".to_string(),
                title: "Second".to_string(),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            };
            let made = app.state.items().create(asked, &admin()).await;
            assert!(made.is_err(), "nobody makes a profile by itself");
        }
        assert_eq!(one_profile(&app.db, id, "still").await, profile);

        // A second type of the kind.
        let name = format!("bg11p14_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let (db, owned) = (app.db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(owned)
                .execute(&db)
                .await;
        });
        let second = ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.clone(),
                label: "Second".to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: None,
                kind: "profile".to_string(),
            },
        )
        .await;
        assert!(second.is_err(), "a second type of kind profile");
        for sql in [
            "INSERT INTO item_type (type, label, plugin, kind) VALUES ($1, 'x', 'core', 'profile')",
            "INSERT INTO item_type (type, label, plugin, kind) VALUES ($1, 'x', 'core', 'content')",
        ] {
            let made = sqlx::query(sql).bind(&name).execute(&app.db).await;
            assert_eq!(made.is_ok(), sql.contains("content"), "{sql}");
        }
        let turned = sqlx::query("UPDATE item_type SET kind = 'profile' WHERE type = $1")
            .bind(&name)
            .execute(&app.db)
            .await;
        assert!(turned.is_err(), "a type turned into a second one");

        // Another author, straight to the table and through the kernel.
        let other = person(app, "bg11p14_other").await;
        // The other account's own profile is out of the way, so only the rule
        // about the author refuses.
        sqlx::query("DELETE FROM item WHERE author_id = $1 AND kind = 4")
            .bind(other)
            .execute(&app.db)
            .await
            .unwrap();
        let given = sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
            .bind(profile)
            .bind(other)
            .execute(&app.db)
            .await;
        assert!(given.is_err(), "a profile given to another account");
        let asked = UpdateItem {
            author_id: Some(other),
            fields: None,
            ..change(json!({}))
        };
        let given = app.state.items().update(profile, asked, &admin()).await;
        assert!(given.is_err(), "a profile given to another account");
        assert_eq!(one_profile(&app.db, id, "at the end").await, profile);
        assert!(profiles(&app.db, other).await.is_empty());
    });
}

/// The seeded type: its notification fields, each private, and quiet hours
/// that are a time of day.
#[test]
fn the_profile_type_has_the_notification_fields() {
    run_test(async {
        let app = shared_app().await;
        let (kind, settings): (String, Value) =
            sqlx::query_as("SELECT kind, settings FROM item_type WHERE type = 'profile'")
                .fetch_one(&app.db)
                .await
                .expect("the profile type");
        assert_eq!(kind, "profile");
        let fields = settings["fields"].as_array().unwrap();
        let named: Vec<(&str, String)> = fields
            .iter()
            .map(|f| {
                let t = &f["field_type"];
                let name = t.as_str().map(str::to_string);
                let name = name.or_else(|| t.as_object()?.keys().next().cloned());
                (f["field_name"].as_str().unwrap(), name.unwrap())
            })
            .collect();
        let expected = [
            ("notify_email", "Boolean"),
            ("notify_site", "Boolean"),
            ("notify_push", "Boolean"),
            ("digest_frequency", "List"),
            ("quiet_hours_start", "Text"),
            ("quiet_hours_end", "Text"),
        ]
        .map(|(name, t)| (name, t.to_string()));
        assert_eq!(named, expected);
        for field in fields {
            assert_eq!(field["settings"]["visibility"], "private", "{field}");
        }

        let id = person(app, "bg11p14_quiet").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let save = |fields: Value| async move {
            app.state
                .items()
                .update(profile, change(fields), &owner(id))
                .await
        };
        for bad in [
            json!({ "quiet_hours_start": "24:00" }),
            json!({ "quiet_hours_end": "7:00" }),
            json!({ "digest_frequency": "hourly" }),
        ] {
            assert!(save(bad.clone()).await.is_err(), "{bad}");
        }
        let good = json!({ "digest_frequency": "weekly", "notify_email": false,
            "quiet_hours_start": "22:30", "quiet_hours_end": "07:00" });
        let saved = save(good).await.expect("save").expect("the profile");
        assert_eq!(saved.fields["digest_frequency"], "weekly");
        assert_eq!(saved.fields["quiet_hours_start"], "22:30");
        assert_eq!(saved.fields["notify_email"], false);
    });
}

// =============================================================================
// Who sees it, and where
// =============================================================================

/// No grant that opens content opens a profile: `access user profiles`, being
/// the person, and `administer users` do.
#[test]
fn who_reads_and_who_changes_a_profile() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_read").await;
        let profile = load(app, one_profile(&app.db, id, "the account").await).await;
        let items = app.state.items();
        let may = |op: &'static str, who: UserContext| {
            let profile = &profile;
            async move { items.check_access(profile, op, &who).await.unwrap() }
        };
        let content = [
            "access content",
            "view any content",
            "edit any content",
            "delete any content",
            "administer content",
            "view any profile",
            "edit any profile",
            "view own content",
            "edit own content",
            "use stages",
        ];
        let mut visitor = UserContext::anonymous();
        assert!(!may("view", visitor.clone()).await, "a visitor");
        visitor.permissions = vec![READS.to_string()];
        assert!(may("view", visitor.clone()).await, "a visitor who may");
        assert!(!may("update", visitor).await);

        assert!(may("view", holding(&[READS])).await);
        assert!(!may("view", holding(&content)).await, "content grants");
        assert!(may("view", owner(id)).await, "the person");
        assert!(may("view", holding(&["administer users"])).await);
        assert!(may("view", admin()).await);
        for op in ["update", "edit", "delete"] {
            assert!(!may(op, holding(&content)).await, "{op}: content grants");
            assert!(!may(op, holding(&[READS])).await, "{op}: a reader");
            assert!(may(op, holding(&["administer users"])).await, "{op}");
        }
        for op in ["update", "edit", "delete"] {
            assert!(may(op, owner(id)).await, "{op}: the person");
        }

        // A blocked account's is read as its page is: by itself and by who
        // administers accounts.
        sqlx::query("UPDATE users SET status = 0 WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.users().invalidate(id);
        assert!(!may("view", holding(&[READS])).await, "a blocked account");
        assert!(may("view", holding(&["administer users"])).await);
        assert!(may("view", owner(id)).await);
    });
}

/// Its fields are private: a reader of profiles is shown none of them, the
/// person and who administers accounts are, on the item and in a gather.
#[test]
fn a_reader_of_profiles_is_shown_no_private_field() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_private").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let gather = register_gather(app, &["profile"]).await;
        for (who, viewer, seen) in [
            ("a reader", holding(&[READS]), false),
            ("the person", owner(id), true),
            (
                "an account administrator",
                holding(&["administer users"]),
                true,
            ),
            ("an administrator", admin(), true),
        ] {
            let (item, _) = app
                .state
                .items()
                .load_for_view(profile, &viewer)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{who} sees the item"));
            assert_eq!(
                item.fields.get("notify_email").is_some(),
                seen,
                "{who}: {}",
                item.fields
            );
            let rows = run_gather(app, &gather, viewer).await;
            let row = rows
                .iter()
                .find(|r| r["id"] == json!(profile))
                .unwrap_or_else(|| panic!("{who}: the profile is in a gather of profiles"));
            assert_eq!(
                row.to_string().contains("notify_email"),
                seen,
                "{who}: {row}"
            );
        }
        let rows = run_gather(app, &gather, holding(&["view any content"])).await;
        assert!(
            rows.is_empty(),
            "no profile without the permission: {rows:?}"
        );
    });
}

/// A gather over the newest items of `kinds`, gone when the test ends.
async fn register_gather(app: &TestApp, kinds: &[&str]) -> String {
    let id = format!("bg11p14_{}", &Uuid::now_v7().simple().to_string()[16..]);
    let query: trovato_kernel::gather::types::GatherQuery = serde_json::from_value(json!({
        "query_id": id, "label": "Profiles", "description": null, "plugin": "core",
        "created": 0, "changed": 0,
        "definition": { "base_table": "item", "kinds": kinds,
            "sorts": [{ "field": "created", "direction": "desc" }] },
        "display": { "items_per_page": 100 },
    }))
    .expect("a gather");
    app.state.gather().register_query(query).await.unwrap();
    let (db, owned) = (app.db.clone(), id.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(owned)
            .execute(&db)
            .await;
    });
    id
}

async fn run_gather(app: &TestApp, id: &str, viewer: UserContext) -> Vec<Value> {
    let params = serde_json::from_value(json!({})).unwrap();
    trovato_kernel::routes::gather::execute_query_only(
        &app.state,
        id,
        params,
        None,
        viewer,
        Some(100),
        None,
    )
    .await
    .expect("run the gather")
    .items
}

/// A profile is no content: no listing, count, feed, search, sitemap, screen,
/// tool or export of content has it, for an administrator or its own person.
/// The other kinds are covered the same way in `item_kinds_listing_test`.
#[test]
fn a_profile_is_in_no_listing_of_content() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, person) = site(app, "bg11p14l").await;
        let profile = one_profile(&app.db, person, "the owner").await;
        let id = profile.to_string();
        // One page of content by the same person, so an empty listing is not
        // what passes.
        let page = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
             fields, tenant_id) VALUES ($1, 'page', 'BG11p14 page', $2, 1, 1, 1, 1, '{}', $3)",
        )
        .bind(page)
        .bind(person)
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let state = &app.state;
        for viewer in [
            UserContext::administrator(person, vec!["administer site".to_string()]),
            UserContext::authenticated(
                person,
                [
                    READS,
                    "access content",
                    "view any content",
                    "edit own content",
                ]
                .map(String::from)
                .to_vec(),
            ),
        ] {
            on(tenant, async {
                let only_page = |what: &str, ids: Vec<Uuid>| {
                    assert_eq!(ids, [page], "{what}");
                };
                let ids = |items: Vec<Item>| items.iter().map(|i| i.id).collect::<Vec<_>>();
                let db = state.db();
                only_page("list_all", ids(Item::list_all(db, 50, 0).await.unwrap()));
                only_page(
                    "list_published",
                    ids(Item::list_published(db, 50, 0).await.unwrap()),
                );
                only_page(
                    "list_promoted",
                    ids(Item::list_promoted(db, 50, 0).await.unwrap()),
                );
                only_page(
                    "list_by_author",
                    ids(Item::list_by_author(db, person).await.unwrap()),
                );
                only_page(
                    "list_owned_by, what cancelling an account unpublishes",
                    ids(Item::list_owned_by(db, person).await.unwrap()),
                );
                only_page(
                    "recent_published_for, the MCP list of recent items",
                    ids(state
                        .items()
                        .recent_published_for(&viewer, 50)
                        .await
                        .unwrap()),
                );
                assert_eq!(Item::count_all(db).await.unwrap(), 1);
                assert_eq!(Item::count_by_author(db, person).await.unwrap(), 1);
                let (rows, total) = state
                    .items()
                    .list_filtered(Some("profile"), None, None, None, 50, 0)
                    .await
                    .unwrap();
                assert_eq!((rows.len(), total), (0, 0), "asked for by its type");
                let (rows, total) = Item::admin_page(
                    db,
                    None,
                    None,
                    None,
                    None,
                    false,
                    None,
                    "changed DESC",
                    50,
                    0,
                )
                .await
                .unwrap();
                assert_eq!((rows.len(), total), (1, 1), "the content screen");

                let panels = trovato_kernel::routes::admin_dashboard::panels(state, &viewer).await;
                let text = serde_json::to_string(&panels).unwrap();
                assert!(!text.contains(&id), "the dashboard: {text}");

                let xml = trovato_kernel::routes::sitemap::chunk_xml(state, 1, 100).await;
                let xml = to_bytes(xml.into_body(), 1024 * 1024).await.unwrap();
                let xml = String::from_utf8_lossy(&xml).into_owned();
                assert!(
                    xml.contains(&page.to_string()) && !xml.contains(&id),
                    "{xml}"
                );

                let visibility = state
                    .items()
                    .search_visibility(&viewer, &[LIVE_STAGE_ID])
                    .await;
                let found = state
                    .search()
                    .search_unrecorded("Profile", &visibility, 50, 0)
                    .await
                    .unwrap();
                assert!(found.results.iter().all(|r| r.id != profile));
            })
            .await;
        }
        let (vector, queued): (bool, i64) = sqlx::query_as(
            "SELECT COALESCE(search_vector, ''::tsvector) = ''::tsvector, \
             (SELECT count(*) FROM search_index_queue WHERE item_id = $1) FROM item WHERE id = $1",
        )
        .bind(profile)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!((vector, queued), (true, 0), "nothing to search");
        let gather = register_gather(app, &[]).await;
        let rows = on(tenant, run_gather(app, &gather, admin())).await;
        assert!(rows.iter().all(|r| r["id"] != json!(profile)), "{rows:?}");
        let state = &app.state;
        let exported = on(tenant, state.config_storage().list("item", None))
            .await
            .expect("list what a config export holds");
        assert!(
            !serde_json::to_string(&exported).unwrap().contains(&id),
            "a config export"
        );
    });
}

/// Over HTTP: its item address leads to the account's page, its JSON address
/// the same, no form of content opens it, and no screen offers to translate it.
#[test]
fn a_profile_has_no_page_or_form_of_content() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        common::ensure_translation_table(app);
        let (_, cookies) = common::owned_login(app, "bg11p14_admin", true).await;
        let id = person(app, "bg11p14_page").await;
        let profile = one_profile(&app.db, id, "the account").await;
        for address in [
            format!("/item/{profile}"),
            format!("/api/v1/item/{profile}"),
        ] {
            let (status, location, _) = get(app, &cookies, &address).await;
            assert_eq!(
                (status, location),
                (StatusCode::MOVED_PERMANENTLY, format!("/user/{id}")),
                "{address}"
            );
            let (status, _, _) = get(app, "", &address).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{address}: a visitor");
        }
        for address in [
            format!("/item/{profile}/edit"),
            format!("/item/{profile}/delete"),
            format!("/item/{profile}/revisions"),
            format!("/admin/content/{profile}/edit"),
            format!("/admin/content/{profile}/translate"),
            format!("/admin/content/{profile}/translate/it"),
            "/item/add/profile".to_string(),
            "/admin/content/add/profile".to_string(),
        ] {
            let (status, location, body) = get(app, &cookies, &address).await;
            assert!(
                status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN,
                "{address}: {status} {location}"
            );
            assert!(!body.contains("notify_email"), "{address}");
        }
        for address in ["/admin/structure/types", "/item/add", "/admin/content"] {
            let (_, _, body) = get(app, &cookies, address).await;
            assert!(
                !body.contains("/types/profile") && !body.contains("/add/profile"),
                "{address} offers the profile type"
            );
        }
        let (status, _, body) = get(app, &cookies, "/api/v1/items?type=profile&per_page=100").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.contains(&profile.to_string()), "{body}");
    });
}

/// What a person downloads of their own data holds their profile, and not among
/// their content. Another person's profile is not theirs to download, though
/// they wrote a translation of it.
#[test]
fn a_persons_data_holds_their_profile_and_nobody_elses() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_mine").await;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let cookies = app.login(&name, PASSWORD).await;
        let profile = one_profile(&app.db, id, "the account").await;
        let other = person(app, "bg11p14_theirs").await;
        let theirs = one_profile(&app.db, other, "the other").await;
        let words = common::translate(&app.db, theirs, "it", "Profilo", json!({})).await;
        sqlx::query("UPDATE item SET author_id = $1 WHERE id = $2")
            .bind(id)
            .bind(words)
            .execute(&app.db)
            .await
            .unwrap();
        let (status, _, body) = get(app, &cookies, "/user/data-export.json").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let data: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(data["items"], json!([]), "a profile is no content");
        let mine = data["profile_fields"].as_array().expect("the profile");
        assert_eq!(mine.len(), 1, "{body}");
        assert_eq!(mine[0]["id"], json!(profile));
        assert_eq!(mine[0]["fields"]["notify_email"], true);
        assert!(!body.contains(&theirs.to_string()), "{body}");
    });
}

/// A profile is of its account's site and shows on no other, whoever asks.
#[test]
fn a_profile_is_on_no_other_site() {
    run_test(async {
        let app = shared_app().await;
        let (one, person) = site(app, "bg11p14x").await;
        let (two, _) = site(app, "bg11p14y").await;
        let profile = one_profile(&app.db, person, "the owner").await;
        let gather = register_gather(app, &["profile"]).await;
        let found = |tenant| {
            let gather = &gather;
            async move {
                let loaded = on(tenant, app.state.items().load(profile)).await.unwrap();
                let rows = on(tenant, run_gather(app, gather, admin())).await;
                let listed = rows.iter().any(|r| r["id"] == json!(profile));
                (loaded.is_some(), listed)
            }
        };
        assert_eq!(found(one).await, (true, true), "its own site");
        assert_eq!(found(two).await, (false, false), "another site");
        app.state.items().invalidate(profile);
        assert_eq!(found(two).await, (false, false), "another, nothing cached");
    });
}

// =============================================================================
// Read for editing, and saved
// =============================================================================

/// An account the previous release made during an upgrade has no profile until
/// the person opens their profile to edit it. Reading it does not make one for
/// anybody else.
#[test]
fn a_missing_profile_is_made_when_its_person_opens_the_form() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = common::owned_login(app, "bg11p14_heal", false).await;
        let id = common::user_id_of(app, &name).await;
        let (_, admin_cookies) = common::owned_login(app, "bg11p14_healer", true).await;
        sqlx::query("DELETE FROM item WHERE author_id = $1 AND kind = 4")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        for address in [format!("/user/{id}"), format!("/admin/people/{id}/edit")] {
            let (status, _, _) = get(app, &admin_cookies, &address).await;
            assert_eq!(status, StatusCode::OK, "{address}");
            assert!(profiles(&app.db, id).await.is_empty(), "{address} wrote");
        }
        let (status, _, _) = get(app, &cookies, "/user/profile").await;
        assert_eq!(status, StatusCode::OK);
        let healed = one_profile(&app.db, id, "the person's own form").await;
        get(app, &cookies, "/user/profile").await;
        assert_eq!(one_profile(&app.db, id, "again").await, healed);
    });
}

/// A save of a profile is told as a save of `/user/profile` is: `tap_user_update`
/// once, and no item tap to a plugin that did not ask for profiles.
#[test]
fn a_saved_profile_fires_the_user_tap_once_and_no_item_tap() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_tap").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let items = tap_log::items_heard_by_the_fixture(app).await;
        items
            .update(profile, change(json!({ "notify_push": true })), &owner(id))
            .await
            .expect("save")
            .expect("the profile");
        let heard = tap_log::heard_naming(&app.db, &[id, profile]).await;
        assert_eq!(
            heard,
            [("user_update".to_string(), json!({ "user_id": id }))],
            "one user tap, as the account form fires"
        );
        // A plugin that names profiles in its manifest is told of the item too.
        let items = tap_log::items_heard_naming(app, &["profile"]).await;
        items
            .update(profile, change(json!({ "notify_push": false })), &owner(id))
            .await
            .expect("save")
            .expect("the profile");
        let heard = tap_log::heard_naming(&app.db, &[id, profile]).await;
        let users = heard.iter().filter(|(tap, _)| tap == "user_update").count();
        assert_eq!(users, 1, "{heard:?}");
        assert!(heard.iter().any(|(tap, _)| tap == "update"), "{heard:?}");
    });
}

// =============================================================================
// Translated
// =============================================================================

/// A translation of a profile is read by who reads the profile, is no content
/// either, and goes with it.
#[test]
fn a_translated_profile_follows_its_profile() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_words").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let words = common::translate(&app.db, profile, "it", "Profilo", json!({})).await;
        let translation = load(app, words).await;
        let items = app.state.items();
        for (who, viewer, sees, changes) in [
            ("a visitor", UserContext::anonymous(), false, false),
            ("a reader", holding(&[READS]), true, false),
            (
                "an editor of content",
                holding(&["view any content", "edit any content", "translate content"]),
                false,
                false,
            ),
            ("the person", owner(id), true, true),
            (
                "an account administrator",
                holding(&["administer users"]),
                true,
                true,
            ),
        ] {
            for (op, expected) in [("view", sees), ("update", changes)] {
                assert_eq!(
                    items.check_access(&translation, op, &viewer).await.unwrap(),
                    expected,
                    "{who}: {op}"
                );
            }
        }
        let exported = app
            .state
            .config_storage()
            .list("item_translation", None)
            .await
            .expect("list what a config export holds");
        let exported = serde_json::to_string(&exported).unwrap();
        assert!(!exported.contains(&profile.to_string()), "a config export");

        delete(app, id).await;
        nothing_left(&app.db, id, profile).await;
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = $1")
            .bind(words)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "the translation");
    });
}

// =============================================================================
// Gone with the account
// =============================================================================

async fn delete(app: &TestApp, id: Uuid) {
    let gone = app
        .state
        .users()
        .delete(id, &admin(), app.state.session_registry())
        .await
        .expect("delete the account");
    assert!(gone);
}

/// Neither the account nor anything of its profile is in the database.
async fn nothing_left(db: &PgPool, id: Uuid, profile: Uuid) {
    let left: Vec<(String, i64)> = sqlx::query_as(
        "SELECT 'users', count(*) FROM users WHERE id = $1 \
         UNION ALL SELECT 'items by the account', count(*) FROM item WHERE author_id = $1 \
         UNION ALL SELECT 'versions by it', count(*) FROM item_revision WHERE author_id = $1 \
         UNION ALL SELECT 'the profile', count(*) FROM item WHERE id = $2 \
         UNION ALL SELECT 'its versions', count(*) FROM item_revision WHERE item_id = $2 \
         UNION ALL SELECT 'its translations', count(*) FROM item WHERE host_id = $2 \
         UNION ALL SELECT 'its references', count(*) FROM item_reference \
           WHERE source_id = $2 OR target_id = $2 \
         UNION ALL SELECT 'its values', count(*) FROM item_unique WHERE item_id = $2",
    )
    .bind(id)
    .bind(profile)
    .fetch_all(db)
    .await
    .unwrap();
    let left: Vec<_> = left.into_iter().filter(|(_, n)| *n > 0).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

/// Two accounts, one after the other, each deleted by `delete`: a profile that
/// was kept under another name would be the second one there.
async fn deleted_leaves_nothing<F, Fut>(prefix: &str, posts_stay: bool, delete: F)
where
    F: Fn(&'static TestApp, Uuid) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let app = shared_app().await;
    for turn in ["the first", "the second"] {
        let id = person(app, prefix).await;
        let profile = one_profile(&app.db, id, turn).await;
        // Two versions, one written by somebody else, and a reference.
        let editor = person(app, &format!("{prefix}_ed")).await;
        for by in [owner(id), {
            let mut by = owner(editor);
            by.permissions = vec!["administer users".to_string()];
            by
        }] {
            let fields = json!({ "digest_frequency": "daily" });
            app.state
                .items()
                .update(profile, change(fields), &by)
                .await
                .expect("save the profile")
                .expect("the profile");
        }
        let post = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed) \
             VALUES ($1, 'page', 'BG11p14 post', $2, 1, 0, 0)",
        )
        .bind(post)
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(post)
                .execute(&db)
                .await;
        });
        sqlx::query(
            "INSERT INTO item_reference \
             (target_id, source_id, field, stage_id, source_live_published, tenant_id) \
             SELECT $1, id, 'bg11p14', stage_id, TRUE, tenant_id FROM item WHERE id = $2",
        )
        .bind(post)
        .bind(profile)
        .execute(&app.db)
        .await
        .unwrap();

        // What the confirmation counts is the post.
        let mut conn = app.db.acquire().await.unwrap();
        let impact = trovato_kernel::services::user_erasure::impact(&mut conn, id)
            .await
            .unwrap();
        drop(conn);
        assert_eq!(impact.items, 1, "{turn}: the post alone is content");
        let released = app.state.users().release_preview(id).await.unwrap();
        assert_eq!(released.unwrap().items, 1, "{turn}: the post alone");

        delete(app, id).await;
        nothing_left(&app.db, id, profile).await;
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = $1")
            .bind(post)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(kept == 1, posts_stay, "{turn}: the post");
        let strays: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item i JOIN users u ON u.id = i.author_id \
             WHERE i.kind = 4 AND u.service_kind IS NOT NULL",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(strays, 0, "{turn}: no profile is a service account's");
    }
}

#[test]
fn deleting_everything_deletes_the_profile() {
    run_test(async {
        deleted_leaves_nothing("bg11p14_del", false, |app, id| async move {
            delete(app, id).await;
        })
        .await;
    });
}

#[test]
fn deleting_an_account_whose_posts_are_reassigned_deletes_the_profile() {
    run_test(async {
        deleted_leaves_nothing("bg11p14_rea", true, |app, id| async move {
            let target = app.state.users().find_by_id(id).await.unwrap().unwrap();
            cancel_account(&app.state, &target, CancelMethod::Reassign, &admin())
                .await
                .expect("delete the account and keep its posts");
        })
        .await;
    });
}

#[test]
fn deleting_an_account_whose_posts_are_released_deletes_the_profile() {
    run_test(async {
        deleted_leaves_nothing("bg11p14_rel", true, |app, id| async move {
            let gone = app
                .state
                .users()
                .delete_releasing(id, &admin(), app.state.session_registry())
                .await
                .expect("release the posts");
            assert!(gone);
        })
        .await;
    });
}

/// The previous release, still serving while the database is upgraded, deletes
/// accounts with its own statements: it hands every item of the account to the
/// `deleted user` account, or to the anonymous one. A profile goes instead.
#[test]
fn the_previous_releases_deletion_leaves_no_profile_either() {
    run_test(async {
        let app = shared_app().await;
        let deleted = common::deleted_user_id(&app.db).await;
        for to in [deleted, Uuid::nil(), deleted] {
            let id = person(app, "bg11p14_prev").await;
            let profile = one_profile(&app.db, id, "the account").await;
            let mut tx = app.db.begin().await.unwrap();
            for sql in [
                "UPDATE item SET author_id = $1 WHERE author_id = $2",
                "UPDATE item_revision SET author_id = $1 WHERE author_id = $2",
            ] {
                sqlx::query(sql)
                    .bind(to)
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .expect(sql);
            }
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .expect("delete the account");
            tx.commit().await.unwrap();
            nothing_left(&app.db, id, profile).await;
        }
        // And a delete of the account's row alone.
        let id = person(app, "bg11p14_row").await;
        let profile = one_profile(&app.db, id, "the account").await;
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .expect("delete the account's row");
        nothing_left(&app.db, id, profile).await;
    });
}

// =============================================================================
// The accounts there were
// =============================================================================

/// The backfill gives each person one, a batch at a time. Stopped half way it
/// keeps what it wrote, and run again it goes on and makes no second one.
#[test]
fn the_backfill_resumes_and_never_makes_two() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_fill").await;
        let pool = db.pool();
        // As the previous release writes them: no profile.
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status) \
             SELECT ('0193a5a0-1111-7000-8000-' || lpad(n::text, 12, '0'))::uuid, 'old_' || n, \
                    '', '', (n % 2)::smallint FROM generate_series(1, 25) n",
        )
        .execute(pool)
        .await
        .unwrap();

        // Somebody holds the 18th account's row, so a run of batches of five
        // stops in the fourth.
        let mut holder = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM users WHERE name = 'old_18' FOR UPDATE")
            .execute(&mut *holder)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        sqlx::raw_sql("SET lock_timeout = '300ms'")
            .execute(&mut *conn)
            .await
            .unwrap();
        let stopped = sqlx::raw_sql("CALL profiles_for_accounts(5)")
            .execute(&mut *conn)
            .await;
        let error = stopped.expect_err("the run was stopped").to_string();
        assert!(error.contains("lock timeout"), "{error}");
        holder.rollback().await.unwrap();
        let first: Vec<(Uuid, Uuid)> =
            sqlx::query_as("SELECT id, author_id FROM item WHERE kind = 4 ORDER BY id")
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(first.len(), 15, "three batches are kept");

        for _ in 0..2 {
            sqlx::raw_sql("RESET lock_timeout; CALL profiles_for_accounts(5)")
                .execute(&mut *conn)
                .await
                .ok();
            sqlx::raw_sql("CALL profiles_for_accounts(5)")
                .execute(&mut *conn)
                .await
                .expect("run it again");
            each_person_has_one(pool, 25).await;
        }
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item i JOIN unnest($1::uuid[], $2::uuid[]) f(id, author) \
             ON f.id = i.id AND f.author = i.author_id",
        )
        .bind(first.iter().map(|f| f.0).collect::<Vec<_>>())
        .bind(first.iter().map(|f| f.1).collect::<Vec<_>>())
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(kept, 15, "the first ones are the ones that stay");
    });
}

// =============================================================================
// What a plugin hears
// =============================================================================

/// `test_item_taps` in an item service of the test's own: it writes every item
/// tap, and `tap_user_update`, to `tit_log`.
mod tap_log {
    use super::*;
    use trovato_kernel::content::ItemService;
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry};

    const PLUGIN: &str = "test_item_taps";

    /// The fixture as shipped, which names no kind of item.
    pub async fn items_heard_by_the_fixture(app: &TestApp) -> Arc<ItemService> {
        service(app, &common::project_root().join("plugins")).await
    }

    /// A copy of it that names `kinds`.
    pub async fn items_heard_naming(app: &TestApp, kinds: &[&str]) -> Arc<ItemService> {
        let dir = common::plugin_copy::copy_with_manifest(PLUGIN, |manifest| {
            format!("item_tap_kinds = {}\n{manifest}", json!(kinds))
        });
        let items = service(app, &dir).await;
        let _ = std::fs::remove_dir_all(dir);
        items
    }

    async fn service(app: &TestApp, dir: &Path) -> Arc<ItemService> {
        // The table the fixture writes, made as `item_taps_by_kind_test` does.
        let mut tx = app.db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(0x0B11_05B0_0001_i64)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS tit_log (id BIGSERIAL PRIMARY KEY, tap TEXT NOT NULL, \
             item_type TEXT NOT NULL, payload TEXT NOT NULL)",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
        runtime.load_plugin(&dir.join(PLUGIN)).unwrap_or_else(|e| {
            panic!("load {PLUGIN} (build it: ./scripts/ci-build-plugins.sh): {e:#}")
        });
        let runtime = Arc::new(runtime);
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
        let services =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                .with_plugin_runtime(runtime);
        let items = Arc::new(ItemService::new(
            app.db.clone(),
            dispatcher,
            services.clone(),
            std::time::Duration::from_secs(60),
            Default::default(),
        ));
        services.set_item_service(&items);
        items
    }

    /// Take what was written that names any of `ids`: the tap and its payload.
    pub async fn heard_naming(db: &PgPool, ids: &[Uuid]) -> Vec<(String, Value)> {
        let mut rows: Vec<(i64, String, String)> = sqlx::query_as(
            "DELETE FROM tit_log WHERE EXISTS \
             (SELECT 1 FROM unnest($1::uuid[]) id WHERE strpos(payload, id::text) > 0) \
             RETURNING id, tap, payload",
        )
        .bind(ids)
        .fetch_all(db)
        .await
        .unwrap();
        rows.sort_by_key(|row| row.0);
        rows.into_iter()
            .map(|(_, tap, payload)| (tap, serde_json::from_str(&payload).unwrap()))
            .collect()
    }
}

/// Run the kernel's migrations, those before `limit` alone when given one, as
/// `trovato migrate` does: on a connection of its own.
async fn migrate(db: &PgPool, limit: Option<i64>) -> Result<(), sqlx::migrate::MigrateError> {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await?;
    if let Some(limit) = limit {
        let before = migrator.migrations.iter().filter(|m| m.version < limit);
        migrator.migrations = before.cloned().collect();
    }
    let own = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.connect_options()).clone())
        .await?;
    let done = migrator.run(&own).await;
    own.close().await;
    done
}

/// The upgrade itself: it stops at a type of the name `profile`, the network's
/// or a site's, and says so; the script `UPGRADING.md` names renames it, with its
/// items; and then the upgrade goes on and makes a profile for the accounts there
/// are.
#[test]
fn the_upgrade_makes_the_profiles_once_the_name_is_free() {
    run_test(async {
        let version: i64 =
            std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .find(|name| name.ends_with("_profile_items_type_and_rules.sql"))
                .and_then(|name| name.split_once('_')?.0.parse().ok())
                .expect("the migration");
        for (label, taken) in [
            (
                "bg11p14_net",
                "INSERT INTO item_type (type, label, plugin, settings, kind) \
                 VALUES ('profile', 'Our people', 'core', '{\"fields\": []}', 'content')",
            ),
            (
                "bg11p14_site",
                "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                 SELECT id, 'profile', 'Our people', '{\"fields\": []}' FROM tenant LIMIT 1",
            ),
        ] {
            let scratch = trovato_test_utils::ScratchDb::create(label).await;
            let db = scratch.pool();
            migrate(db, Some(version)).await.expect("the kernel before");
            let (account, item) = (Uuid::now_v7(), Uuid::now_v7());
            sqlx::query(
                "INSERT INTO users (id, name, pass, mail, status) \
                 VALUES ($1, 'before', '', 'before@example.com', 1)",
            )
            .bind(account)
            .execute(db)
            .await
            .unwrap();
            sqlx::query(sqlx::AssertSqlSafe(taken))
                .execute(db)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields) VALUES ($1, 'profile', 'Kept', 1, $2, 1, 1, $3, '{}')",
            )
            .bind(item)
            .bind(account)
            .bind(LIVE_STAGE_ID)
            .execute(db)
            .await
            .unwrap();
            let e = migrate(db, None).await.expect_err("the upgrade stops");
            let told = format!("{:#}", anyhow::Error::from(e));
            assert!(told.contains("UPGRADING.md"), "{label}: {told}");
            assert!(told.contains("`profile`"), "{label}: {told}");

            let script = "scripts/upgrade/rename-translation-type.sql";
            let mut cure = std::fs::read_to_string(common::project_root().join(script)).unwrap();
            let site: String = sqlx::query_scalar("SELECT machine_name FROM tenant LIMIT 1")
                .fetch_one(db)
                .await
                .unwrap();
            let of = if label == "bg11p14_site" { &*site } else { "" };
            for (line, now) in [
                ("rename.old = 'translation';", "rename.old = 'profile';"),
                (
                    "rename.new = 'article_translation';",
                    "rename.new = 'people';",
                ),
                ("rename.site = '';", &format!("rename.site = '{of}';")),
            ] {
                assert!(cure.contains(line), "{line}");
                cure = cure.replace(line, now);
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(cure))
                .execute(db)
                .await
                .expect("rename the type");
            migrate(db, None).await.expect("the upgrade goes on");
            let kept: (String, i16) = sqlx::query_as("SELECT type, kind FROM item WHERE id = $1")
                .bind(item)
                .fetch_one(db)
                .await
                .unwrap();
            assert_eq!(kept, ("people".to_string(), 0), "{label}: its items");
            one_profile(db, account, label).await;
        }
    });
}
