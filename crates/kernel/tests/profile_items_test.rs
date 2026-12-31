#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every account has a profile item (BG11 part 14): made with the account by
//! every path that makes one, on the account's site, one for each account,
//! seen by who may read profiles, listed with no content, and gone with the
//! account however it is deleted.
//!
//! The tests about one account use the shared app and accounts of their own.
//! Those that read a whole database (the backfill, `trovato generate`, an
//! account that cannot have its profile) take a scratch one. The upgrade is in
//! `profile_items_upgrade_test`.
//!
//! Requires Postgres and Redis, and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "common/profiles.rs"]
mod profiles;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use profiles::{SHIPPED, forget_heard, heard_naming, on, one_profile, profile_type, profiles};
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

async fn load(app: &TestApp, id: Uuid) -> Item {
    app.state.items().load(id).await.unwrap().expect("the item")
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
        // In the cache of items, with the site it was on.
        load(app, profile).await;
        let machine = format!("bg11p14a-{}", &Uuid::now_v7().simple().to_string()[16..]);
        let taken = tenant_service::create_site(&app.db, "Taken", &machine, free, None, None, None)
            .await
            .expect("make a site");
        remove_site(app, taken.tenant.id);
        assert_eq!(taken.owner_id, free, "its profile does not tie the account");
        assert_eq!(one_profile(&app.db, free, "adopted").await, profile);
        assert_eq!(profiles(&app.db, free).await[0].1, taken.tenant.id);
        common::settle_cache_generations().await;
        let there = on(taken.tenant.id, app.state.items().load(profile)).await;
        assert!(there.unwrap().is_some(), "it is found on its site at once");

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
        // One type and one listing for every test: this one lists its own account's.
        let mine = json!([{ "field": "author_id", "operator": "equals", "value": id }]);
        let gather = register_gather(app, &["profile"], mine).await;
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

/// A gather over the newest items of `kinds` that meet `filters`, gone when the test ends.
async fn register_gather(app: &TestApp, kinds: &[&str], filters: Value) -> String {
    let id = format!("bg11p14_{}", &Uuid::now_v7().simple().to_string()[16..]);
    let query: trovato_kernel::gather::types::GatherQuery = serde_json::from_value(json!({
        "query_id": id, "label": "Profiles", "description": null, "plugin": "core",
        "created": 0, "changed": 0,
        "definition": { "base_table": "item", "kinds": kinds, "filters": filters,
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
        let gather = register_gather(app, &[], json!([])).await;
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
        let gather = register_gather(app, &["profile"], json!([])).await;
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
        // The presave tap is given no id, so the title says whose save it is.
        let title = format!("BG11p14 {}", Uuid::now_v7());
        let save = |push: bool| UpdateItem {
            title: Some(title.clone()),
            ..change(json!({ "notify_push": push }))
        };
        let marks = [id.to_string(), profile.to_string(), title.clone()];
        let items = tap_log::items_heard_by_the_fixture(app).await;
        forget_heard(&app.db, &marks);
        items
            .update(profile, save(true), &owner(id))
            .await
            .expect("save")
            .expect("the profile");
        let heard = heard_naming(&app.db, &marks).await;
        assert_eq!(
            heard,
            [("user_update".to_string(), json!({ "user_id": id }))],
            "one user tap, as the account form fires"
        );
        // A plugin that names profiles in its manifest is told of the item too.
        let items = tap_log::items_heard_naming(app, &["profile"]).await;
        items
            .update(profile, save(false), &owner(id))
            .await
            .expect("save")
            .expect("the profile");
        let heard = heard_naming(&app.db, &marks).await;
        let users = heard.iter().filter(|(tap, _)| tap == "user_update").count();
        assert_eq!(users, 1, "{heard:?}");
        for asked in ["presave", "update"] {
            assert!(heard.iter().any(|(tap, _)| tap == asked), "{heard:?}");
        }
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
         UNION ALL SELECT 'its values', count(*) FROM item_unique WHERE item_id = $2 \
         UNION ALL SELECT 'its addresses', count(*) FROM url_alias \
           WHERE source IN ('/item/' || $2::text, '/user/' || $1::text) \
         UNION ALL SELECT 'its counts', count(*) FROM item_aggregate \
           WHERE key IN ($1::text, $2::text) \
         UNION ALL SELECT 'its place in the search queue', count(*) FROM search_index_queue \
           WHERE item_id = $2",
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

        // Links to it, by its own path, by an address it was given and by the person's page.
        let address = format!("/ada-{id}");
        save_at(app, id, profile, &address)
            .await
            .expect("give it an address");
        let menu = menu_with(
            app,
            &[
                format!("/item/{profile}"),
                address,
                format!("/user/{id}"),
                "/about".to_string(),
            ],
        )
        .await;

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
        let links: Vec<String> = sqlx::query_scalar(
            "SELECT COALESCE(fields->>'_path', fields->'link'->>'uri') FROM item \
             WHERE kind = 7 AND menu_name = $1",
        )
        .bind(&menu)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(links, ["/about"], "{turn}: no link to the profile is left");
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = $1")
            .bind(post)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(kept == 1, posts_stay, "{turn}: the post");
        let strays: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item i JOIN users u ON u.id = i.author_id \
             WHERE i.id = $1 AND u.service_kind IS NOT NULL",
        )
        .bind(profile)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(strays, 0, "{turn}: the profile is no service account's");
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
        // Three batches, and the four of the fourth that nobody held.
        assert_eq!(first.len(), 19, "what was written is kept");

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
        assert_eq!(kept, 19, "the first ones are the ones that stay");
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
}

// =============================================================================
// Not read around its rule
// =============================================================================

/// Give the profile of `id` the notification fields `fields`, as stored.
async fn set_fields(db: &PgPool, profile: Uuid, fields: Value) {
    sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
        .bind(profile)
        .bind(fields)
        .execute(db)
        .await
        .unwrap();
}

/// Run `definition`, a gather nobody saved, as `viewer`: its rows and its
/// total. `exposed` are the visitor's filter values and `args` the address's.
async fn gather_of(
    app: &TestApp,
    definition: Value,
    viewer: &UserContext,
    exposed: Value,
    args: &[(&str, &str)],
) -> (Vec<Value>, u64) {
    let context = trovato_kernel::gather::QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: args
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
        ..Default::default()
    };
    let result = app
        .state
        .gather()
        .execute_definition(
            &serde_json::from_value(definition.clone()).expect("a definition"),
            &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
            1,
            serde_json::from_value(exposed).unwrap(),
            LIVE_STAGE_ID,
            &context,
        )
        .await
        .unwrap_or_else(|e| panic!("{definition}: {e:#}"));
    (result.items, result.total)
}

/// A published page of `author`'s titled `title`, gone when the test ends.
async fn page_by(app: &TestApp, author: Uuid, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed) \
         VALUES ($1, 'page', $2, $3, 1, 1, 1)",
    )
    .bind(id)
    .bind(title)
    .bind(author)
    .execute(&app.db)
    .await
    .unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// The viewers a gather is asked as: a reader of content, one of profiles, the
/// person `id`, and an administrator.
fn asked_as(id: Uuid) -> [(&'static str, UserContext); 4] {
    let mut person = owner(id);
    person.permissions = vec!["access content".to_string()];
    [
        ("a reader", holding(&["access content"])),
        ("a reader of profiles", holding(&["access content", READS])),
        ("the person", person),
        ("an administrator", admin()),
    ]
}

/// A gather that reaches `item` from another row never reaches a profile, for
/// anybody: not as a joined row, a filter, or the answer of an `exists`.
#[test]
fn a_joined_item_is_never_a_profile() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_join").await;
        let profile = one_profile(&app.db, id, "the account").await;
        set_fields(&app.db, profile, json!({ "digest_frequency": "weekly" })).await;
        let page = page_by(app, id, "BG11p14 joined page").await;
        let kind = json!({ "field": "kind", "operator": "equals", "value": 4 });
        let weekly =
            json!({ "field": "fields.digest_frequency", "operator": "equals", "value": "weekly" });
        let base = |relationship: Value, filters: Vec<Value>| {
            let mut all = vec![json!({ "field": "author_id", "operator": "equals", "value": id })];
            all.extend(filters);
            json!({ "base_table": "item", "filters": all, "relationships": [relationship] })
        };
        let joined = |join: &str, conditions: Value| {
            json!({ "name": "p", "target_table": "item", "local_field": "author_id",
                "foreign_field": "author_id", "join_type": join, "conditions": conditions })
        };
        let shown = |mut definition: Value| {
            definition["fields"] = json!([
                { "field_name": "id" },
                { "field_name": "fields.digest_frequency", "table_alias": "p", "label": "theirs" },
            ]);
            definition
        };
        let exists = json!({ "name": "p", "target_table": "item", "local_field": "author_id",
            "foreign_field": "author_id", "mode": "exists", "conditions": [kind, weekly] });
        for (who, viewer) in asked_as(id) {
            let read = |definition: Value| {
                let viewer = viewer.clone();
                async move { gather_of(app, definition, &viewer, json!({}), &[]).await }
            };
            for join in ["inner", "right"] {
                let (rows, total) = read(shown(base(joined(join, json!([kind])), vec![]))).await;
                assert_eq!((rows.len(), total), (0, 0), "{who}: {join} {rows:?}");
            }
            let (rows, total) = read(shown(base(joined("left", json!([kind])), vec![]))).await;
            assert_eq!(total, 1, "{who}: {rows:?}");
            assert_eq!(rows[0]["id"], json!(page), "{who}");
            assert_eq!(rows[0]["theirs"], Value::Null, "{who}");
            // With no condition, the page alone is joined to itself.
            let (rows, total) = read(shown(base(joined("inner", json!([])), vec![]))).await;
            assert_eq!((rows.len(), total), (1, 1), "{who}: {rows:?}");
            let mut on_p = weekly.clone();
            on_p["table_alias"] = json!("p");
            let (rows, total) =
                read(shown(base(joined("left", json!([])), vec![on_p.clone()]))).await;
            assert_eq!((rows.len(), total), (0, 0), "{who}, filtered: {rows:?}");
            let (rows, total) = read(base(exists.clone(), vec![])).await;
            assert_eq!((rows.len(), total), (0, 0), "{who}, exists: {rows:?}");
            let not = json!({ "field": "p", "operator": "not_exists", "value": null });
            let (_, total) = read(base(exists.clone(), vec![not])).await;
            assert_eq!(total, 1, "{who}: not exists says nothing either");
        }
    });
}

/// Nor a translation of one, as an item or under the old table's name; the
/// translation of a page is joined as before.
#[test]
fn a_joined_translation_is_never_a_profiles() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_jointr").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let page = page_by(app, id, "BG11p14 translated page").await;
        let mark = Uuid::now_v7().simple().to_string();
        for (of, title) in [(profile, "profile"), (page, "page")] {
            common::translate(&app.db, of, "it", &format!("{title} {mark}"), json!({})).await;
        }
        for (table, name) in [("item", "id"), ("item_translation", "item_id")] {
            // Every row of the site beside every other: only the title narrows.
            let of = |title: &str, mode: &str| {
                json!({ "base_table": "item",
                    "filters": [{ "field": "id", "operator": "equals", "value": page }],
                    "relationships": [{ "name": "t", "target_table": table, "mode": mode,
                        "local_field": "tenant_id", "foreign_field": "tenant_id", "conditions": [
                            { "field": "title", "operator": "equals",
                              "value": format!("{title} {mark}") }] }],
                    "fields": if mode == "join" {
                        json!([{ "field_name": "id" },
                               { "field_name": name, "table_alias": "t" }])
                    } else { json!([]) } })
            };
            for (who, viewer) in asked_as(id) {
                for mode in ["join", "exists"] {
                    let (rows, total) =
                        gather_of(app, of("profile", mode), &viewer, json!({}), &[]).await;
                    assert_eq!(
                        (rows.len(), total),
                        (0, 0),
                        "{who}, {table} {mode}: {rows:?}"
                    );
                    let (rows, _) = gather_of(app, of("page", mode), &viewer, json!({}), &[]).await;
                    assert_eq!(rows.len(), 1, "{who}, {table} {mode}: a page's");
                }
            }
        }
    });
}

/// Who may read profiles but not their fields learns none of a field from the
/// rows a listing has, their order or their number: whatever sets the filter,
/// and in the words of a translation too.
#[test]
fn a_listing_says_nothing_of_a_profiles_hidden_fields() {
    run_test(async {
        let app = shared_app().await;
        let (one, two) = (
            person(app, "bg11p14_steer").await,
            person(app, "bg11p14_steer").await,
        );
        let mut words = Vec::new();
        for (id, digest) in [(one, "weekly"), (two, "daily")] {
            let profile = one_profile(&app.db, id, "the account").await;
            let fields = json!({ "digest_frequency": digest });
            set_fields(&app.db, profile, fields.clone()).await;
            words.push(common::translate(&app.db, profile, "it", "Profilo", fields).await);
        }
        let page = page_by(app, one, "BG11p14 beside profiles").await;
        let reader = holding(&["access content", READS]);
        let manager = holding(&["access content", READS, "administer users"]);
        let mut own = owner(one);
        own.permissions = vec!["access content".to_string(), READS.to_string()];

        let profiles = json!({ "field": "author_id", "operator": "in", "value": [one, two] });
        let translations = json!({ "field": "id", "operator": "in", "value": words });
        for (kinds, scope, always) in [
            (json!(["profile"]), &profiles, 0),
            (json!(["content", "profile"]), &profiles, 0),
            (json!(["translation"]), &translations, 0),
            (json!(["profile", "translation"]), &profiles, 0),
        ] {
            let by = |filter: Value, place: &str| {
                let mut definition = json!({ "base_table": "item", "kinds": kinds,
                    "filters": [scope] });
                match place {
                    "filters" => definition["filters"].as_array_mut().unwrap().push(filter),
                    _ => definition["filter_groups"] = json!([{ "filters": [filter] }]),
                }
                definition
            };
            let digest = |value: Value, exposed: bool| {
                json!({ "field": "fields.digest_frequency", "operator": "equals",
                    "value": value, "exposed": exposed })
            };
            for place in ["filters", "filter_groups"] {
                for viewer in [&reader, &manager, &own] {
                    let mut totals = Vec::new();
                    for value in ["weekly", "daily", "never"] {
                        // A fixed value, one of the address, and the visitor's.
                        let fixed = gather_of(
                            app,
                            by(digest(json!(value), false), place),
                            viewer,
                            json!({}),
                            &[],
                        )
                        .await
                        .1;
                        let arg = by(digest(json!({ "url_arg": "d" }), false), place);
                        let argued = gather_of(app, arg, viewer, json!({}), &[("d", value)])
                            .await
                            .1;
                        let asked = if place == "filters" {
                            gather_of(
                                app,
                                by(digest(Value::Null, true), place),
                                viewer,
                                json!({ "fields.digest_frequency": value }),
                                &[],
                            )
                            .await
                            .1
                        } else {
                            0
                        };
                        totals.push([fixed, argued, asked]);
                    }
                    let what = format!("{kinds} in {place}: {totals:?}");
                    if viewer.id == reader.id {
                        assert_eq!(totals[0], totals[1], "{what}");
                        assert_eq!(totals[1], totals[2], "{what}");
                        assert_eq!(totals[0][..2], [always, always], "{what}");
                    } else {
                        // Who is shown the field finds by it: the person their own.
                        assert_eq!(totals[0][0], totals[0][1], "{what}");
                        assert!(totals[0][0] >= 1 || kinds[0] == "translation", "{what}");
                        assert_eq!(totals[2][..2], [0, 0], "{what}");
                    }
                }
            }
        }

        // The order.
        let sorted = |kinds: Value, scope: &Value, direction: &str| {
            json!({ "base_table": "item", "kinds": kinds, "filters": [scope], "sorts": [
                { "field": "fields.digest_frequency", "direction": direction }] })
        };
        let ids = |rows: Vec<Value>| {
            rows.into_iter()
                .map(|r| r["id"].clone())
                .collect::<Vec<_>>()
        };
        for (kinds, scope) in [
            (json!(["profile"]), &profiles),
            (json!(["content", "profile"]), &profiles),
            (json!(["translation"]), &translations),
        ] {
            let mut orders = Vec::new();
            for direction in ["asc", "desc"] {
                let definition = sorted(kinds.clone(), scope, direction);
                let (rows, total) = gather_of(app, definition, &reader, json!({}), &[]).await;
                assert_eq!(total as usize, rows.len(), "{kinds}");
                let mut rows = ids(rows);
                rows.retain(|r| *r != json!(page));
                orders.push(rows);
            }
            let other_way: Vec<Value> = orders[1].iter().rev().cloned().collect();
            assert!(
                orders[0] == orders[1] || (orders[0].len() < 2 && orders[0] == other_way),
                "{kinds}: {orders:?}"
            );
        }
        // A listing of profiles alone keeps its rows when the order is dropped,
        // and one beside content keeps the content.
        let (rows, _) = gather_of(
            app,
            sorted(json!(["profile"]), &profiles, "asc"),
            &reader,
            json!({}),
            &[],
        )
        .await;
        assert_eq!(rows.len(), 2);
        let mixed = sorted(json!(["content", "profile"]), &profiles, "asc");
        let (rows, _) = gather_of(app, mixed, &reader, json!({}), &[]).await;
        assert!(rows.iter().any(|r| r["id"] == json!(page)), "{rows:?}");
        // A filter on what everybody who reads the profile sees is as it was.
        let plain = json!({ "base_table": "item", "kinds": ["profile"], "filters": [profiles,
            { "field": "author_id", "operator": "equals", "value": two }] });
        assert_eq!(gather_of(app, plain, &reader, json!({}), &[]).await.1, 1);
    });
}

/// The options of a filter are values of fields: a profile gives them only to
/// who is shown its fields, and a translation of it no more.
#[test]
fn a_filters_options_hold_no_hidden_field_of_a_profile() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_facet").await;
        let other = person(app, "bg11p14_facet").await;
        let mark = format!("v{}", Uuid::now_v7().simple());
        let tag = Uuid::now_v7();
        for account in [id, other] {
            let profile = one_profile(&app.db, account, "the account").await;
            let fields = json!({ "digest_frequency": mark, "topics": [tag] });
            set_fields(&app.db, profile, fields.clone()).await;
            common::translate(&app.db, profile, "it", "Profilo", fields).await;
        }
        let gather = app.state.gather();
        let mut own = owner(id);
        own.permissions = vec![READS.to_string()];
        for (who, viewer, shown) in [
            ("a visitor", UserContext::anonymous(), false),
            ("a reader", holding(&[READS]), false),
            ("the person", own, true),
            (
                "who administers accounts",
                holding(&["administer users"]),
                true,
            ),
            ("an administrator", admin(), true),
        ] {
            for kind in ["profile", "translation"] {
                let mut definition: trovato_kernel::gather::QueryDefinition =
                    serde_json::from_value(json!({ "base_table": "item", "kinds": [kind] }))
                        .unwrap();
                let access = gather
                    .facet_access(&definition, &viewer, &[LIVE_STAGE_ID])
                    .await
                    .unwrap();
                let tags = gather
                    .fetch_faceted_reachable_tag_ids(
                        "fields.topics",
                        "",
                        &[],
                        "fields.topics",
                        &Default::default(),
                        &access,
                    )
                    .await
                    .unwrap();
                // The options of translations are drawn by the content rule, which
                // admits none.
                let expected = shown && kind == "profile";
                if kind == "profile" || !viewer.is_admin() {
                    assert_eq!(tags.contains(&tag), expected, "{who}: tags of a {kind}");
                }
                definition.item_type = Some(kind.to_string());
                let access = gather
                    .facet_access(&definition, &viewer, &[LIVE_STAGE_ID])
                    .await
                    .unwrap();
                let values = gather
                    .fetch_distinct_values("fields.digest_frequency", kind, &access)
                    .await
                    .unwrap();
                if kind == "profile" || !viewer.is_admin() {
                    assert_eq!(values.values.contains(&mark), expected, "{who}: {kind}");
                }
            }
        }
    });
}

// =============================================================================
// At the same moment
// =============================================================================

async fn backend(conn: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// Until `asked` answers. One that never does hangs: the test says what it
/// waited for, rather than run until something stops it. No other test waits by
/// the clock, and none is quicker or slower for this.
async fn until<T>(what: &str, mut asked: impl AsyncFnMut() -> Option<T>) -> T {
    let hangs = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(answer) = asked().await {
            return answer;
        }
        assert!(
            std::time::Instant::now() < hangs,
            "it hangs: {what} did not come about"
        );
        tokio::task::yield_now().await;
    }
}

/// The session that waits for a lock one of `holders` has, in a statement that
/// says `says`: the one of `run`, not any other on a shared database. `None` when
/// `run` ended without.
async fn waiter<T>(
    db: &PgPool,
    run: &tokio::task::JoinHandle<T>,
    holders: &[i32],
    says: &str,
) -> Option<i32> {
    until(&format!("a wait for the lock by `{says}`"), async || {
        let ended = run.is_finished();
        // As who signed in: the role a session takes sees no other's statement.
        let mut asking = db.begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL ROLE NONE")
            .execute(&mut *asking)
            .await
            .unwrap();
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
             AND pid <> ALL($1) AND pg_blocking_pids(pid) && $1 \
             AND position($2 IN query) > 0 LIMIT 1",
        )
        .bind(holders)
        .bind(says)
        .fetch_optional(&mut *asking)
        .await
        .unwrap();
        asking.rollback().await.unwrap();
        found.map(Some).or(ended.then_some(None))
    })
    .await
}

/// Until `run` waits for a lock `holder` has, in a statement that says `says`:
/// whether it does. `false` when it ended without.
async fn waits_for<T>(
    db: &PgPool,
    run: &tokio::task::JoinHandle<T>,
    holder: i32,
    says: &str,
) -> bool {
    waiter(db, run, &[holder], says).await.is_some()
}

/// A database of its own with a second site and, as the previous release writes
/// them, `accounts` accounts with no profile.
async fn unhealed(prefix: &str, accounts: i32) -> (trovato_test_utils::ScratchDb, Uuid, Vec<Uuid>) {
    let db = common::migrated_db::migrated_scratch_db(prefix).await;
    let site = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'Second', 'second')")
        .bind(site)
        .execute(db.pool())
        .await
        .unwrap();
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO users (id, name, pass, mail, status) \
         SELECT ('0193a5a0-2222-7000-8000-' || lpad(n::text, 12, '0'))::uuid, 'late_' || n, \
                '', '', 1 FROM generate_series(1, $1) n RETURNING id",
    )
    .bind(accounts)
    .fetch_all(db.pool())
    .await
    .unwrap();
    (db, site, ids)
}

const MOVE: &str = "UPDATE users SET tenant_id = $2 WHERE id = $1";
const HEAL: &str = "SELECT create_profiles(ARRAY[$1::uuid])";

/// A profile made at the moment its account moves to another site ends on the
/// account's site, whichever comes first.
#[test]
fn a_profile_made_while_its_account_moves_is_on_the_accounts_site() {
    run_test(async {
        let (db, site, ids) = unhealed("bg11p14_move", 2).await;
        let pool = db.pool();
        for (id, moves_first) in [(ids[0], false), (ids[1], true)] {
            let mut first = pool.begin().await.unwrap();
            let holder = backend(&mut first).await;
            let second = pool.clone();
            let run = if moves_first {
                sqlx::query(MOVE)
                    .bind(id)
                    .bind(site)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(async move { sqlx::query(HEAL).bind(id).execute(&second).await })
            } else {
                sqlx::query(HEAL)
                    .bind(id)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(
                    async move { sqlx::query(MOVE).bind(id).bind(site).execute(&second).await },
                )
            };
            let says = if moves_first { HEAL } else { MOVE };
            let waited = waits_for(pool, &run, holder, says).await;
            first.commit().await.unwrap();
            run.await.unwrap().expect("the second one");
            assert_eq!(
                profiles(pool, id).await.len(),
                1,
                "moves first: {moves_first}"
            );
            assert_eq!(
                profiles(pool, id).await[0].1,
                site,
                "moves first: {moves_first}, waited: {waited}"
            );
            assert!(waited, "moves first: {moves_first}");
        }
    });
}

/// Neither an account that is deleted nor a site that is keeps a profile made
/// meanwhile, and none of them stops the other.
#[test]
fn a_profile_made_while_its_account_or_site_goes_goes_too() {
    run_test(async {
        let (db, site, ids) = unhealed("bg11p14_gone", 4).await;
        let pool = db.pool();
        sqlx::query("UPDATE users SET tenant_id = $1 WHERE id = ANY($2)")
            .bind(site)
            .bind(&ids[2..])
            .execute(pool)
            .await
            .unwrap();
        for (id, goes_first, sql, key) in [
            (ids[0], false, "DELETE FROM users WHERE id = $1", ids[0]),
            (ids[1], true, "DELETE FROM users WHERE id = $1", ids[1]),
            (ids[2], false, "DELETE FROM users WHERE id = $1", ids[2]),
            (ids[3], true, "DELETE FROM tenant WHERE id = $1", site),
        ] {
            let mut first = pool.begin().await.unwrap();
            let holder = backend(&mut first).await;
            let second = pool.clone();
            let run = if goes_first {
                sqlx::query(sql)
                    .bind(key)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(async move { sqlx::query(HEAL).bind(id).execute(&second).await })
            } else {
                sqlx::query(HEAL)
                    .bind(id)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(async move { sqlx::query(sql).bind(key).execute(&second).await })
            };
            assert!(
                waits_for(pool, &run, holder, if goes_first { HEAL } else { sql }).await,
                "{sql}, first: {goes_first}"
            );
            first.commit().await.unwrap();
            run.await.unwrap().expect("no deadlock and no error");
            assert!(
                profiles(pool, id).await.is_empty(),
                "{sql}, first: {goes_first}"
            );
        }
    });
}

/// The backfill never holds one account while it waits for another, so nothing
/// that takes accounts in another order can deadlock with it.
#[test]
fn the_backfill_waits_holding_nothing() {
    run_test(async {
        let (db, _, ids) = unhealed("bg11p14_order", 3).await;
        let pool = db.pool();
        let lock = "SELECT 1 FROM users WHERE id = $1 FOR UPDATE";
        let mut other = pool.begin().await.unwrap();
        let holder = backend(&mut other).await;
        sqlx::query(lock)
            .bind(ids[1])
            .execute(&mut *other)
            .await
            .unwrap();
        let filling = pool.clone();
        let run = tokio::spawn(async move {
            sqlx::raw_sql("CALL profiles_for_accounts(10)")
                .execute(&filling)
                .await
        });
        assert!(
            waits_for(pool, &run, holder, "profiles_for_accounts").await,
            "it waits for the account"
        );
        // The accounts on both sides of it: refused at once if they are held.
        for id in [ids[0], ids[2]] {
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(id)
                .execute(&mut *other)
                .await
                .expect("the backfill holds no account while it waits");
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(ids[1])
            .execute(&mut *other)
            .await
            .unwrap();
        other.commit().await.unwrap();
        run.await.unwrap().expect("the backfill ends");
        for (id, left) in ids.into_iter().zip([1, 0, 1]) {
            assert_eq!(profiles(pool, id).await.len(), left);
        }
    });
}

// =============================================================================
// Through the other doors
// =============================================================================

/// An import record can neither write a profile nor change the type of them.
#[test]
fn an_import_changes_no_profile_and_not_their_type() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_imp").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let says = "is an account's profile, which";
        for item_type in ["profile", "page"] {
            let line = json!({ "type": "item", "id": profile, "item_type": item_type,
                "title": "Taken", "author_id": id, "created": 1, "changed": 4_000_000_000_i64 });
            let error =
                trovato_kernel::import::import(&app.state, line.to_string().as_bytes(), false)
                    .await
                    .expect_err("a record of a profile");
            let error = format!("{error:?}");
            assert!(error.contains(says), "{item_type}: {error}");
        }
        assert_eq!(one_profile(&app.db, id, "after it").await, profile);

        let stored = ItemType::find_by_type(&app.db, "profile")
            .await
            .unwrap()
            .unwrap();
        let mut open = stored.clone();
        open.settings["fields"][0]["settings"]["visibility"] = json!("public");
        let mut fewer = stored.clone();
        fewer.settings["fields"] = json!([]);
        for changed in [open, fewer] {
            let entity = trovato_kernel::config_storage::ConfigEntity::ItemType(changed);
            let error = app.state.config_storage().save(&entity).await;
            let error = format!("{:#}", error.expect_err("a record of the profile type"));
            assert!(error.contains("the kernel's own"), "{error}");
        }
        let after = ItemType::find_by_type(&app.db, "profile")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.settings, stored.settings);
    });
}

/// A group holds no profile: its type cannot list them, and one that says so
/// from before the name was the kernel's still takes none in.
#[test]
fn a_group_holds_no_profile() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_grp").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let groups = app.state.groups();
        let name = format!("bg11p14_g{}", &Uuid::now_v7().simple().to_string()[20..]);
        let mut kind = trovato_kernel::group::GroupType::new(
            &name,
            "BG11p14",
            trovato_kernel::group::GroupVisibility::Private,
        );
        let (db, owned) = (app.db.clone(), name.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM group_type WHERE machine_name = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(&owned).execute(&db).await;
            }
        });
        groups.save_type(&kind).await.expect("a group type");
        kind.content_types
            .push(trovato_kernel::group::GroupContentType {
                item_type: "profile".to_string(),
                cardinality: 1,
            });
        let error = groups
            .save_type(&kind)
            .await
            .expect_err("profiles as content");
        assert!(format!("{error:#}").contains("profile"), "{error:#}");
        let mut named = kind.clone();
        named.machine_name = "profile".to_string();
        named.content_types.clear();
        groups
            .save_type(&named)
            .await
            .expect_err("a group of the name");

        sqlx::query(
            "UPDATE group_type SET config = jsonb_set(config, '{content_types}', \
             '[{\"item_type\": \"profile\", \"cardinality\": 1}]') WHERE machine_name = $1",
        )
        .bind(&name)
        .execute(&app.db)
        .await
        .unwrap();
        let group = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed) \
             VALUES ($1, $2, 'BG11p14 group', $3, 1, 1, 1)",
        )
        .bind(group)
        .bind(&name)
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
        let error = groups.add_content(group, profile).await;
        let error = format!("{:#}", error.expect_err("a profile in a group"));
        assert!(error.contains("profile"), "{error}");
        let line = json!({ "type": "relationship", "id": Uuid::now_v7(), "group_id": group,
            "item_id": profile, "created": 1 })
        .to_string();
        let error = trovato_kernel::import::import(&app.state, line.as_bytes(), false)
            .await
            .expect_err("a relationship record of a profile");
        let error = format!("{error:?}");
        assert!(
            error.contains("a profile belongs to its account"),
            "{error}"
        );
    });
}

/// An administrator of accounts on one site does not reach the profile of an
/// account of another, and no export of accounts or groups holds any.
#[test]
fn a_profile_is_reached_from_no_other_site_and_in_no_export() {
    run_test(async {
        let app = shared_app().await;
        let (here, person_here) = site(app, "bg11p14x").await;
        let (there, person_there) = site(app, "bg11p14y").await;
        let colleague = on(here, person(app, "bg11p14x_admin")).await;
        let manages = |id: Uuid| {
            let mut who = owner(id);
            who.permissions = vec!["administer users".to_string(), READS.to_string()];
            who
        };
        let profile = one_profile(&app.db, person_here, "the owner").await;
        let items = app.state.items();
        let save = |tenant: Uuid, manager: UserContext| async move {
            let fields = change(json!({ "digest_frequency": "daily" }));
            on(tenant, items.update(profile, fields, &manager)).await
        };
        assert!(
            save(there, manages(person_there)).await.unwrap().is_none(),
            "from another site"
        );
        let network = on(DEFAULT_TENANT_ID, items.load(profile)).await.unwrap();
        assert!(network.is_none(), "from the network's own site");
        assert!(on(there, items.load(profile)).await.unwrap().is_none());
        let mut deny = Vec::new();
        for (tenant, viewer) in [(there, manages(person_there)), (here, holding(&[READS]))] {
            let words = json!({});
            let write = on(
                tenant,
                items.translate(profile, "it", "Profilo", &words, &viewer),
            );
            deny.push(write.await.is_err());
        }
        assert_eq!(deny, [true, true], "no translation either");
        assert!(
            save(here, manages(colleague)).await.unwrap().is_some(),
            "on its own"
        );

        let exports = on(here, async {
            let users = trovato_kernel::import::export_users(&app.db).await.unwrap();
            let groups = trovato_kernel::import::export_groups(&app.db)
                .await
                .unwrap();
            serde_json::to_string(&(users, groups)).unwrap()
        })
        .await;
        assert!(
            exports.contains(&person_here.to_string()),
            "the account is in it"
        );
        for hidden in [
            profile.to_string().as_str(),
            "digest_frequency",
            "notify_email",
        ] {
            assert!(!exports.contains(hidden), "{hidden}");
        }
    });
}

// =============================================================================
// What the upgrade leaves of the rest
// =============================================================================

/// A profile is as old as its account: one made by the upgrade is no newer than
/// one made with an account.
#[test]
fn a_profile_is_as_old_as_its_account() {
    run_test(async {
        let (db, _, ids) = unhealed("bg11p14_age", 2).await;
        let pool = db.pool();
        sqlx::query("UPDATE users SET created = to_timestamp(1400000000) WHERE id = $1")
            .bind(ids[0])
            .execute(pool)
            .await
            .unwrap();
        sqlx::raw_sql("CALL profiles_for_accounts(10)")
            .execute(pool)
            .await
            .unwrap();
        for id in ids {
            let (account, created, changed, version): (i64, i64, i64, i64) = sqlx::query_as(
                "SELECT floor(extract(epoch FROM u.created))::bigint, i.created, i.changed, r.created \
                 FROM users u JOIN item i ON i.author_id = u.id AND i.kind = 4 \
                 JOIN item_revision r ON r.id = i.current_revision_id WHERE u.id = $1",
            )
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!([created, changed, version], [account; 3]);
        }
    });
}

/// A language something is still written in is not deleted, and the profiles in
/// it are not touched to find that out: the refusal waits for nobody who holds
/// one. A language only profiles are in goes, and they move to the default.
#[test]
fn a_language_that_cannot_go_leaves_the_profiles_alone() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_lang").await;
        let pool = db.pool();
        let id = Uuid::now_v7();
        for sql in [
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ('xx', 'Leaving', 9, false, 'ltr')",
            "INSERT INTO users (id, name, pass, mail, status) SELECT $1, 'speaker', '', '', 1",
        ] {
            let query = sqlx::query(sql);
            let query = if sql.contains("$1") {
                query.bind(id)
            } else {
                query
            };
            query.execute(pool).await.expect(sql);
        }
        sqlx::query(HEAL).bind(id).execute(pool).await.unwrap();
        let profile = one_profile(pool, id, "the account").await;
        let page = Uuid::now_v7();
        sqlx::query("UPDATE item SET language = 'xx' WHERE id = $1")
            .bind(profile)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, language) \
             VALUES ($1, 'page', 'Written in it', $2, 1, 1, 1, 'xx')",
        )
        .bind(page)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();

        let mut other = pool.begin().await.unwrap();
        let holder = backend(&mut other).await;
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(profile)
            .execute(&mut *other)
            .await
            .unwrap();
        let deleting = pool.clone();
        let run =
            tokio::spawn(
                async move { trovato_kernel::models::Language::delete(&deleting, "xx").await },
            );
        let waited = waits_for(pool, &run, holder, "item").await;
        other.rollback().await.unwrap();
        let error = run.await.unwrap().expect_err("a page is written in it");
        assert!(error.to_string().contains("1 item(s)"), "{error:#}");
        assert!(!waited, "it held the profiles before it refused");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(page)
            .execute(pool)
            .await
            .unwrap();
        let gone = trovato_kernel::models::Language::delete(pool, "xx").await;
        assert!(gone.expect("only a profile is in it"));
        let language: String = sqlx::query_scalar("SELECT language FROM item WHERE id = $1")
            .bind(profile)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(language, "en");
    });
}

// =============================================================================
// Found by the third review
// =============================================================================

/// A `RIGHT` join keeps the rows its condition refuses. From a table that is not
/// `item`, no rule about the listed row takes a profile out again, so the join
/// itself has to.
#[test]
fn a_right_join_from_another_table_reaches_no_profile() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_right").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let words = common::translate(&app.db, profile, "it", "Profilo", json!({})).await;
        let page = page_by(app, id, "BG11p14 right").await;
        let table = format!("bg11p14_{}", &Uuid::now_v7().simple().to_string()[16..]);
        let (db, owned) = (app.db.clone(), table.clone());
        defer_cleanup(move || async move {
            let drop = format!("DROP TABLE IF EXISTS {owned}");
            let _ = sqlx::query(sqlx::AssertSqlSafe(drop)).execute(&db).await;
        });
        let create = format!("CREATE TABLE {table} (id uuid, about uuid)");
        sqlx::query(sqlx::AssertSqlSafe(create))
            .execute(&app.db)
            .await
            .unwrap();
        for (target, named, on) in [
            ("item", "id", "id"),
            ("item_translation", "item_id", "item_id"),
        ] {
            for name in ["p", "original"] {
                let definition = json!({ "base_table": table, "stage_aware": false,
                    "relationships": [{ "name": name, "target_table": target, "join_type": "right",
                        "local_field": "about", "foreign_field": on }],
                    "filters": [{ "field": named, "table_alias": name, "operator": "in",
                        "value": [profile, words, page] }] });
                let result = app
                    .state
                    .gather()
                    .execute_for_plugin(
                        &serde_json::from_value(definition.clone()).unwrap(),
                        1,
                        50,
                        &[LIVE_STAGE_ID],
                        &trovato_kernel::gather::QueryContext {
                            viewer: Some(admin()),
                            ..Default::default()
                        },
                        &trovato_kernel::gather::PluginScope {
                            own_base: true,
                            own_tables: vec![table.clone()],
                        },
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{definition}: {e:#}"));
                // The page, which is no profile, and has no translation.
                let pages = u64::from(target == "item");
                assert_eq!(result.total, pages, "{target} as {name}");
            }
        }
    });
}

/// The options drawn from translations hold back a profile's by the rule for the
/// fields itself. The rule for the item admits no translation today, so no answer
/// shows that: the rule is read from what the options are drawn by.
#[test]
fn the_options_of_translations_name_the_rule_of_a_profiles_fields() {
    run_test(async {
        let app = shared_app().await;
        let rule = "the original";
        for (kinds, viewer, held_back) in [
            (json!(["translation"]), holding(&[READS]), true),
            (json!(["profile"]), holding(&[READS]), true),
            (json!(["content"]), holding(&[READS]), false),
            (
                json!(["translation"]),
                holding(&["administer users"]),
                false,
            ),
        ] {
            let definition =
                serde_json::from_value(json!({ "base_table": "item", "kinds": kinds })).unwrap();
            let access = app
                .state
                .gather()
                .facet_access(&definition, &viewer, &[LIVE_STAGE_ID])
                .await
                .unwrap();
            assert_eq!(
                format!("{access:?}").contains(rule),
                held_back,
                "{kinds}: {access:?}"
            );
        }
    });
}

/// Until the session `pid` waits for a lock, whoever has it.
async fn blocked(db: &PgPool, pid: i32) {
    until(&format!("a lock session {pid} waits for"), async || {
        let waits: bool = sqlx::query_scalar("SELECT cardinality(pg_blocking_pids($1)) > 0")
            .bind(pid)
            .fetch_one(db)
            .await
            .unwrap();
        waits.then_some(())
    })
    .await;
}

/// The account a test signs in with goes under the lock of the guard that
/// keeps the last administrator: removed between the two counts of another
/// test's deletion, on a database with no other administrator, it made that
/// deletion a refused one.
#[test]
fn a_tests_administrator_is_not_removed_while_an_account_is_deleted() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_adm").await;
        let mut guard = db.pool().begin().await.unwrap();
        trovato_kernel::models::role::AdminGuard::begin(&mut guard)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *guard)
            .await
            .unwrap();
        let pool = db.pool().clone();
        let run = tokio::spawn(async move { common::remove_account(&pool, "nobody").await });
        let waited = waits_for(db.pool(), &run, holder, "pg_advisory_xact_lock").await;
        guard.commit().await.unwrap();
        run.await.unwrap().unwrap();
        assert!(waited, "removed beside a deletion under way");
    });
}

/// Making a group type gives every site its types, and each site's `system`
/// role the right to make them. A role that goes at that moment, as each test
/// that removes its site has it, is waited for and passed over.
#[test]
fn a_site_that_loses_its_role_meanwhile_stops_no_group_type() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_role").await;
        let made = tenant_service::create_site_with_new_owner(
            db.pool(),
            "Second",
            "second",
            "owner",
            "owner@example.com",
            None,
            None,
            None,
        )
        .await
        .expect("make a site");
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, kind, template) \
             VALUES ('club', 'Club', 'core', 'content', TRUE)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut removal = db.pool().begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *removal)
            .await
            .unwrap();
        let gone =
            sqlx::query("DELETE FROM roles WHERE tenant_id = $1 AND machine_name = 'system'")
                .bind(made.tenant.id)
                .execute(&mut *removal)
                .await
                .unwrap();
        assert_eq!(gone.rows_affected(), 1);
        let pool = db.pool().clone();
        let run = tokio::spawn(async move {
            trovato_kernel::services::site_templates::give_item_types(&pool, &["club".to_string()])
                .await
        });
        assert!(waits_for(db.pool(), &run, holder, "role_permissions").await);
        removal.commit().await.unwrap();
        assert_eq!(run.await.unwrap().expect("the sites' types"), 1);
    });
}

/// What writes a profile, or hangs a row on it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Writes {
    /// Its owner saves it.
    Owner,
    /// Who administers accounts saves it.
    Manager,
    /// Its owner, who may translate, writes a translation of it.
    Translator,
}

/// What takes a profile away with its account.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Goes {
    /// A new site takes the account over.
    Adopted,
    /// The account is deleted.
    Deleted,
}

/// A write of a profile and the end of its account where it is, begun in either
/// order while a third session holds the profile, so that both are under way
/// when it lets go: neither ends the other as a deadlock, and nothing of the
/// first is lost.
async fn a_write_beside(writes: Writes, goes: Goes, write_first: bool) {
    let app = shared_app().await;
    let what = format!("{writes:?} {goes:?}, the write first: {write_first}");
    let id = person(app, "bg11p14_beside").await;
    let manager = person(app, "bg11p14_manager").await;
    let profile = one_profile(&app.db, id, "the account").await;
    let writing = move || {
        tokio::spawn(async move {
            let items = app.state.items();
            let by = match writes {
                Writes::Owner => owner(id),
                Writes::Manager => UserContext::administrator(manager, Vec::new()),
                Writes::Translator => UserContext::administrator(id, Vec::new()),
            };
            if writes == Writes::Translator {
                let made = items
                    .save_translation(profile, "it", "Profilo", &json!({}), &by)
                    .await;
                return made.map(|_| true);
            }
            let words = change(json!({ "digest_frequency": "weekly" }));
            let saved = items.update(profile, words, &by).await;
            saved.map(|item| item.is_some())
        })
    };
    let going = move || {
        tokio::spawn(async move {
            if goes == Goes::Deleted {
                let sessions = app.state.session_registry();
                let gone = app.state.users().delete(id, &admin(), sessions).await;
                return gone.map(|_| None);
            }
            let machine = format!("bg11p14b-{}", &Uuid::now_v7().simple().to_string()[16..]);
            let made =
                tenant_service::create_site(&app.db, "Taker", &machine, id, None, None, None).await;
            made.map(|made| Some((made.tenant.id, made.owner_id)))
        })
    };
    // What either waits for the profile in.
    let ends = match goes {
        Goes::Adopted => "UPDATE users",
        Goes::Deleted => "FROM item",
    };
    let mut gate = app.db.begin().await.unwrap();
    let held = backend(&mut gate).await;
    sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
        .bind(profile)
        .execute(&mut *gate)
        .await
        .unwrap();
    let (write, gone) = if write_first {
        let write = writing();
        let first = waiter(&app.db, &write, &[held], "FROM item")
            .await
            .expect("it waits");
        let gone = going();
        let second = waiter(&app.db, &gone, &[held, first], "users").await;
        assert!(second.is_some(), "{what}: the second waits too");
        (write, gone)
    } else {
        let gone = going();
        let first = waiter(&app.db, &gone, &[held], ends)
            .await
            .expect("it waits");
        let write = writing();
        let second = waiter(&app.db, &write, &[held, first], "users").await;
        assert!(second.is_some(), "{what}: the second waits too");
        (write, gone)
    };
    gate.rollback().await.unwrap();
    let (write, gone) = (write.await.unwrap(), gone.await.unwrap());
    let gone = gone.unwrap_or_else(|e| panic!("{what}: the account: {e:#}"));
    // Here and not in the task: a cleanup belongs to the thread that asks for it.
    if let Some((site, _)) = gone {
        remove_site(app, site);
    }
    if write_first {
        let written = *write
            .as_ref()
            .unwrap_or_else(|e| panic!("{what}: the write: {e:#}"));
        // Its answer reads the item again, and a deletion may have come by then.
        assert!(
            written || goes == Goes::Deleted,
            "{what}: the profile was there to write"
        );
    } else if let Err(e) = &write {
        // The item is gone, or on a site the writer is not of: a refusal.
        let told = format!("{e:#}");
        assert!(!told.contains("deadlock"), "{what}: {told}");
    }
    let Some((site, owned_by)) = gone else {
        nothing_left(&app.db, id, profile).await;
        return;
    };
    // A site takes over who has written nothing but their profile, and copies
    // anybody else.
    if owned_by == id {
        assert_eq!(profiles(&app.db, id).await, [(profile, site)], "{what}");
    }
    if writes != Writes::Translator {
        // One a manager wrote in is still its account's.
        assert_eq!(owned_by, id, "{what}: the site has the account");
        let digest: Option<String> =
            sqlx::query_scalar("SELECT fields ->> 'digest_frequency' FROM item WHERE id = $1")
                .bind(profile)
                .fetch_one(&app.db)
                .await
                .unwrap();
        // One that comes second finds the profile on its new site, or is refused.
        let weekly = digest.as_deref() == Some("weekly");
        assert_eq!(weekly, write.is_ok(), "{what}: {digest:?}");
    }
}

/// An app on a database of its own, with a site whose owner has a profile: the
/// site, the owner and the profile.
async fn a_sites_profile(
    prefix: &str,
) -> (trovato_test_utils::ScratchDb, &'static TestApp, [Uuid; 3]) {
    let own = common::migrated_db::migrated_scratch_db(prefix).await;
    let app = TestApp::with_config(|config| config.database_url = own.url()).await;
    let made = tenant_service::create_site_with_new_owner(
        &app.db,
        "Second",
        "second",
        "owner",
        "owner@example.com",
        None,
        None,
        None,
    )
    .await
    .expect("make a site");
    let profile = one_profile(&app.db, made.owner_id, "the owner").await;
    (
        own,
        Box::leak(Box::new(app)),
        [made.tenant.id, made.owner_id, profile],
    )
}

/// The owner's save of the profile, or of a translation of it, on its site.
fn saving(
    app: &'static TestApp,
    [site, id, profile]: [Uuid; 3],
    translates: bool,
) -> tokio::task::JoinHandle<anyhow::Result<bool>> {
    tokio::spawn(async move {
        let items = app.state.items();
        if translates {
            let by = UserContext::administrator(id, Vec::new());
            let made = on(
                site,
                items.save_translation(profile, "it", "P", &json!({}), &by),
            )
            .await;
            return made.map(|_| true);
        }
        let words = change(json!({ "digest_frequency": "weekly" }));
        let saved = on(site, items.update(profile, words, &owner(id))).await;
        saved.map(|item| item.is_some())
    })
}

/// A plugin told of a deletion in progress may save the profile of who leaves,
/// and the deletion waits for the plugin: a wait the database knows nothing of.
/// The save gives up with a refusal, and the deletion goes on.
#[test]
fn a_save_the_accounts_deletion_waits_for_is_refused() {
    run_test(async {
        let (_own, app, of) = a_sites_profile("bg11p14_tap").await;
        let [_, id, profile] = of;
        // As `delete_account` has it while it tells the plugins.
        let mut deletion = app.db.begin().await.unwrap();
        sqlx::query("SELECT service_kind FROM users WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *deletion)
            .await
            .unwrap();
        for translates in [false, true] {
            let save = saving(app, of, translates);
            until("the end of the save", async || {
                save.is_finished().then_some(())
            })
            .await;
            let error = save.await.unwrap().expect_err("the account is held");
            let told = format!("{error:#}");
            assert!(
                told.contains("account is being changed or deleted"),
                "translates: {translates}: {told}"
            );
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&mut *deletion)
            .await
            .expect("the deletion goes on");
        deletion.commit().await.unwrap();
        nothing_left(&app.db, id, profile).await;
    });
}

/// An import of a translation of a profile, of a version of it and of its end each
/// hold the account before the profile, as its deletion does: the deletion, which
/// has the account already, gets the profile and does not wait for the import.
#[test]
fn an_import_of_a_profiles_translation_holds_the_account_first() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_imptr").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let words = Uuid::now_v7();
        for record in [
            json!({ "type": "translation", "id": words, "item_id": profile, "language": "it",
                "title": "Profilo", "author_id": id, "created": 10, "changed": 20 }),
            json!({ "type": "revision", "id": Uuid::now_v7(), "item_id": words,
                "author_id": id, "title": "Prima", "created": 15 }),
            json!({ "type": "delete", "kind": "translation", "id": words }),
        ] {
            // As `delete_account` has it before it takes the profile.
            let mut deletion = app.db.begin().await.unwrap();
            let held = backend(&mut deletion).await;
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
                .bind(id)
                .execute(&mut *deletion)
                .await
                .unwrap();
            let line = record.to_string();
            let import = tokio::spawn(async move {
                trovato_kernel::import::import(&app.state, line.as_bytes(), false).await
            });
            assert!(
                waits_for(&app.db, &import, held, "FROM users").await,
                "{record}: the import waits for the account"
            );
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(profile)
                .execute(&mut *deletion)
                .await
                .unwrap_or_else(|e| panic!("{record}: the import holds the profile: {e}"));
            deletion.rollback().await.unwrap();
            import
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{record}: {e:#}"));
        }
        // The earlier version, the translation, and the one that took it off the site.
        let versions: Vec<(String, i16)> = sqlx::query_as(
            "SELECT title, status FROM item_revision WHERE item_id = $1 ORDER BY status DESC, title",
        )
        .bind(words)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let versions: Vec<(&str, i16)> = versions.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        assert_eq!(versions, [("Prima", 1), ("Profilo", 1), ("Profilo", 0)]);
    });
}

/// From now on the database `db`, the test's own, keeps a row of
/// `version_told` for each version written, with the limit on waits it was written
/// under: also of a version that is deleted again.
async fn tell_versions(db: &PgPool) {
    sqlx::raw_sql(
        "CREATE TABLE version_told (wait_limit TEXT); \
         CREATE FUNCTION tell_version() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         INSERT INTO version_told VALUES (current_setting('lock_timeout')); \
         RETURN NEW; END $$; \
         CREATE TRIGGER tells_version BEFORE INSERT ON item_revision \
         FOR EACH ROW EXECUTE FUNCTION tell_version()",
    )
    .execute(db)
    .await
    .unwrap();
}

/// The limit is for the account alone: what a save waits for after it, it waits
/// for as every save does.
#[test]
fn a_profile_save_waits_for_the_rest_as_any_save_does() {
    run_test(async {
        let (_own, app, of) = a_sites_profile("bg11p14_put").await;
        tell_versions(&app.db).await;
        for translates in [false, true] {
            assert!(saving(app, of, translates).await.unwrap().expect("a save"));
        }
        let usual: String = sqlx::query_scalar("SELECT current_setting('lock_timeout')")
            .fetch_one(&app.db)
            .await
            .unwrap();
        let limits: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT wait_limit FROM version_told")
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(limits, [usual]);
    });
}

/// A profile saved while the row of its site is deleted, which takes the site,
/// then its items, then its accounts: before the save begins, between what it
/// holds first and the profile, and between the profile and its new version. The
/// two wait for each other, and nothing of the site is left.
#[test]
fn a_profile_save_and_the_deletion_of_its_site_wait_for_each_other() {
    run_test(async {
        for translates in [false, true] {
            for (nth, stops) in [
                "SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE",
                "SELECT 1 FROM item WHERE author_id = $1 FOR UPDATE",
                "LOCK TABLE item_revision IN SHARE MODE",
            ]
            .into_iter()
            .enumerate()
            {
                let (_own, app, of) = a_sites_profile("bg11p14_site").await;
                tell_versions(&app.db).await;
                let what = format!("translates: {translates}, {stops}");
                let [site, id, _] = of;
                let mut gate = app.db.begin().await.unwrap();
                let held = backend(&mut gate).await;
                let stop = sqlx::query(stops);
                let stop = if stops.contains("$1") {
                    stop.bind(id)
                } else {
                    stop
                };
                stop.execute(&mut *gate).await.unwrap();
                let deleting = || {
                    tokio::spawn(async move {
                        sqlx::query("DELETE FROM tenant WHERE id = $1")
                            .bind(site)
                            .execute(&app.db)
                            .await
                    })
                };
                let gone_says = "DELETE FROM tenant";
                let (save, gone) = if nth == 0 {
                    // The profile is deleted, and the account waited for.
                    let gone = deleting();
                    let first = waiter(&app.db, &gone, &[held], gone_says).await;
                    let first = first.expect("the deletion waits");
                    let save = saving(app, of, translates);
                    let second = waiter(&app.db, &save, &[first], "").await;
                    assert!(second.is_some(), "{what}: the save waits");
                    (save, gone)
                } else {
                    let save = saving(app, of, translates);
                    let first = waiter(&app.db, &save, &[held], "item").await;
                    let first = first.expect("the save waits");
                    let gone = deleting();
                    let second = waiter(&app.db, &gone, &[held, first], gone_says).await;
                    assert!(second.is_some(), "{what}: the deletion waits");
                    (save, gone)
                };
                gate.rollback().await.unwrap();
                let (save, gone) = (save.await.unwrap(), gone.await.unwrap());
                gone.unwrap_or_else(|e| panic!("{what}: the site: {e:#}"));
                // Of a profile that is gone there is nothing to translate.
                if let Err(e) = save {
                    let told = format!("{e:#}");
                    assert!(nth == 0 && !told.contains("deadlock"), "{what}: {told}");
                }
                // The save's own answer reads the item again, which may be gone
                // with the site by then: whether it was written is told here.
                let written: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM version_told)")
                        .fetch_one(&app.db)
                        .await
                        .unwrap();
                assert_eq!(written, nth > 0, "{what}");
                assert!(profiles(&app.db, id).await.is_empty(), "{what}");
            }
        }
    });
}

/// A profile saved while a site takes its account over, by its owner and by who
/// administers accounts.
#[test]
fn a_profile_save_and_a_site_that_takes_the_account_wait_for_each_other() {
    run_test(async {
        for writes in [Writes::Owner, Writes::Manager] {
            for write_first in [true, false] {
                a_write_beside(writes, Goes::Adopted, write_first).await;
            }
        }
    });
}

/// A menu of the test's own with a link written with each of `paths`.
async fn menu_with(app: &TestApp, paths: &[String]) -> String {
    let menu = format!("bg11p14-{}", &Uuid::now_v7().simple().to_string()[16..]);
    common::defer_menu_cleanup(&app.db, &menu);
    let (db, name) = (app.db.clone(), menu.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE kind = 7 AND menu_name = $1")
            .bind(name)
            .execute(&db)
            .await;
    });
    for path in paths {
        let link = trovato_kernel::models::CreateMenuLink {
            menu_name: Some(menu.clone()),
            path: path.clone(),
            title: "Ada".to_string(),
            parent_id: None,
            weight: None,
            hidden: None,
            plugin: None,
            stage_id: None,
        };
        trovato_kernel::models::MenuLink::create(&app.db, link)
            .await
            .expect("a link");
    }
    menu
}

/// The profile saved with the address `address`, by its owner.
async fn save_at(app: &TestApp, id: Uuid, profile: Uuid, address: &str) -> anyhow::Result<()> {
    let alias = trovato_kernel::content::item_alias::AliasWrite::Set(address.to_string());
    let words = change(json!({ "digest_frequency": "daily" }));
    app.state
        .items()
        .update_addressed(profile, words, None, None, alias, &owner(id))
        .await
        .map(|saved| assert!(saved.is_some()))
}

/// Whoever writes a menu link holds its menu and then refers to an account, so what
/// takes both of a person's takes the menus of the links to their profile first: a
/// save that changes its address, each way the account is deleted, and a site that
/// takes it over. While one waits for the menu, the account is free.
#[test]
fn the_menus_of_links_to_a_profile_are_held_before_its_account() {
    run_test(async {
        let app = shared_app().await;
        for way in [
            "a save",
            "deleted",
            "deleted by the row",
            "imported",
            "adopted",
        ] {
            let id = person(app, "bg11p14_menus").await;
            let profile = one_profile(&app.db, id, way).await;
            // A deletion finds it by the person's page too.
            let path = match way {
                "a save" => format!("/item/{profile}"),
                _ => format!("/user/{id}"),
            };
            let menu = menu_with(app, &[path]).await;
            let mut gate = app.db.begin().await.unwrap();
            let held = backend(&mut gate).await;
            sqlx::query("SELECT 1 FROM menu WHERE name = $1 FOR NO KEY UPDATE")
                .bind(&menu)
                .execute(&mut *gate)
                .await
                .unwrap();
            let run = tokio::spawn(async move {
                match way {
                    "a save" => save_at(app, id, profile, &format!("/ada-{id}"))
                        .await
                        .map(|()| None),
                    "deleted" => {
                        let sessions = app.state.session_registry();
                        let gone = app.state.users().delete(id, &admin(), sessions).await;
                        gone.map(|_| None)
                    }
                    "deleted by the row" => trovato_kernel::models::User::delete(&app.db, id)
                        .await
                        .map(|_| None),
                    "imported" => {
                        let line =
                            json!({ "type": "delete", "kind": "user", "id": id }).to_string();
                        trovato_kernel::import::import(&app.state, line.as_bytes(), false)
                            .await
                            .map(|_| None)
                    }
                    _ => {
                        let machine = format!("bg11p14m-{}", &id.simple().to_string()[16..]);
                        tenant_service::create_site(
                            &app.db, "Taker", &machine, id, None, None, None,
                        )
                        .await
                        .map(|made| Some(made.tenant.id))
                    }
                }
            });
            assert!(
                waits_for(&app.db, &run, held, "menu").await,
                "{way}: it waits for the menu"
            );
            // As the link it writes refers to the account.
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE NOWAIT")
                .bind(id)
                .execute(&mut *gate)
                .await
                .unwrap_or_else(|e| panic!("{way}: it holds the account: {e}"));
            gate.rollback().await.unwrap();
            let site: Option<Uuid> = run
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{way}: {e:#}"));
            if let Some(site) = site {
                remove_site(app, site);
            }
            let links: i64 =
                sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 7 AND menu_name = $1")
                    .bind(&menu)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(
                links,
                i64::from(way == "a save"),
                "{way}: the link to the profile"
            );
        }
    });
}

/// Two ends of one account at once: it is deleted on its screen, which holds the account
/// while it tells the plugins and then takes the menus, while an import deletes it or a
/// new site takes it over, which take the menus first. One waits for the other from its
/// start, so neither is ended as a deadlock.
#[test]
fn two_ends_of_an_account_take_turns() {
    run_test(async {
        let app = shared_app().await;
        for way in ["imported", "adopted"] {
            let id = person(app, "bg11p14_ends").await;
            let profile = one_profile(&app.db, id, way).await;
            let menu = menu_with(app, &[format!("/item/{profile}")]).await;
            let mut gate = app.db.begin().await.unwrap();
            let held = backend(&mut gate).await;
            sqlx::query("SELECT 1 FROM menu WHERE name = $1 FOR NO KEY UPDATE")
                .bind(&menu)
                .execute(&mut *gate)
                .await
                .unwrap();
            let run = tokio::spawn(async move {
                if way == "imported" {
                    let line = json!({ "type": "delete", "kind": "user", "id": id }).to_string();
                    return trovato_kernel::import::import(&app.state, line.as_bytes(), false)
                        .await
                        .map(|_| None);
                }
                let machine = format!("bg11p14e-{}", &id.simple().to_string()[16..]);
                tenant_service::create_site(&app.db, "Taker", &machine, id, None, None, None)
                    .await
                    .map(|made| Some(made.tenant.id))
            });
            let first = waiter(&app.db, &run, &[held], "menu")
                .await
                .expect("the first waits for the menu");
            let screen = tokio::spawn(async move {
                let sessions = app.state.session_registry();
                app.state.users().delete(id, &admin(), sessions).await
            });
            let second = waiter(&app.db, &screen, &[held, first], "").await;
            assert!(second.is_some(), "{way}: the second waits too");
            gate.rollback().await.unwrap();
            let (run, screen) = (run.await.unwrap(), screen.await.unwrap());
            if let Ok(Some(site)) = &run {
                remove_site(app, *site);
            }
            run.unwrap_or_else(|e| panic!("{way}: {e:#}"));
            screen.unwrap_or_else(|e| panic!("{way}, the screen: {e:#}"));
            nothing_left(&app.db, id, profile).await;
        }
    });
}

/// The deletion of a language holds it and then moves the profiles written in it. So
/// what writes a profile again and refers to its language takes the language first: a
/// save that gives it an address, and a site that takes the account over. While one
/// waits for the language, the profile is free.
#[test]
fn a_profiles_language_is_held_before_the_profile() {
    run_test(async {
        let app = shared_app().await;
        for way in ["a save", "adopted"] {
            let language = format!("x{}", &Uuid::now_v7().simple().to_string()[26..]);
            // Before the account's, so that it runs after: the profile refers to it.
            let (db, old) = (app.db.clone(), language.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM language WHERE id = $1")
                    .bind(old)
                    .execute(&db)
                    .await;
            });
            let id = person(app, "bg11p14_lang").await;
            let profile = one_profile(&app.db, id, way).await;
            sqlx::query("INSERT INTO language (id, label) VALUES ($1, 'Old')")
                .bind(&language)
                .execute(&app.db)
                .await
                .unwrap();
            sqlx::query("UPDATE item SET language = $2 WHERE id = $1")
                .bind(profile)
                .bind(&language)
                .execute(&app.db)
                .await
                .unwrap();
            let mut gate = app.db.begin().await.unwrap();
            let held = backend(&mut gate).await;
            sqlx::query("SELECT 1 FROM language WHERE id = $1 FOR UPDATE")
                .bind(&language)
                .execute(&mut *gate)
                .await
                .unwrap();
            let run = tokio::spawn(async move {
                if way == "a save" {
                    return save_at(app, id, profile, &format!("/ada-{id}"))
                        .await
                        .map(|()| None);
                }
                let machine = format!("bg11p14g-{}", &id.simple().to_string()[16..]);
                tenant_service::create_site(&app.db, "Taker", &machine, id, None, None, None)
                    .await
                    .map(|made| Some(made.tenant.id))
            });
            assert!(
                waits_for(&app.db, &run, held, "").await,
                "{way}: it waits for the language"
            );
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(profile)
                .execute(&mut *gate)
                .await
                .unwrap_or_else(|e| panic!("{way}: it holds the profile: {e}"));
            gate.rollback().await.unwrap();
            let site: Option<Uuid> = run
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{way}: {e:#}"));
            if let Some(site) = site {
                remove_site(app, site);
            }
        }
    });
}

/// A profile saved while its account is deleted.
#[test]
fn a_profile_save_and_the_deletion_of_its_account_wait_for_each_other() {
    run_test(async {
        for writes in [Writes::Owner, Writes::Manager] {
            for write_first in [true, false] {
                a_write_beside(writes, Goes::Deleted, write_first).await;
            }
        }
    });
}

/// And one that is translated meanwhile.
#[test]
fn a_profiles_translation_and_the_end_of_its_account_wait_for_each_other() {
    run_test(async {
        for goes in [Goes::Adopted, Goes::Deleted] {
            for write_first in [true, false] {
                a_write_beside(Writes::Translator, goes, write_first).await;
            }
        }
    });
}

/// A site that is deleted while a profile is being made on it waits for the
/// profile, whichever step the making has reached: the site is held before the
/// account, as its deletion takes them.
#[test]
fn a_site_that_goes_waits_for_a_profile_half_made() {
    run_test(async {
        let (db, site, ids) = unhealed("bg11p14_half", 1).await;
        let pool = db.pool();
        sqlx::query(MOVE)
            .bind(ids[0])
            .bind(site)
            .execute(pool)
            .await
            .unwrap();
        // Nobody writes an item meanwhile, so the making stops at its insert,
        // with the account held.
        let mut other = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE item IN SHARE MODE")
            .execute(&mut *other)
            .await
            .unwrap();
        let mut making = pool.acquire().await.unwrap();
        let maker = backend(&mut making).await;
        let id = ids[0];
        let made =
            tokio::spawn(async move { sqlx::query(HEAL).bind(id).execute(&mut *making).await });
        blocked(pool, maker).await;
        let mut going = pool.acquire().await.unwrap();
        let goer = backend(&mut going).await;
        let gone = tokio::spawn(async move {
            sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(site)
                .execute(&mut *going)
                .await
        });
        blocked(pool, goer).await;
        other.rollback().await.unwrap();
        made.await.unwrap().expect("the profile is made");
        gone.await.unwrap().expect("and the site goes after it");
        assert!(profiles(pool, id).await.is_empty(), "with the profile");
    });
}

/// A site that takes an account over waits for whoever is at work on the
/// account, holding nothing of it: that session may still change the account.
#[test]
fn a_site_that_takes_an_account_over_does_not_deadlock_with_its_change() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_adopt").await;
        let pool = db.pool();
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, pass, mail, status) \
             VALUES ('0193a5a0-3333-7000-8000-000000000001', 'free', '', '', 1) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(HEAL).bind(id).execute(pool).await.unwrap();
        let mut first = pool.begin().await.unwrap();
        let holder = backend(&mut first).await;
        // What a reference to the account takes, then a change of it.
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
            .bind(id)
            .execute(&mut *first)
            .await
            .unwrap();
        let second = pool.clone();
        let run = tokio::spawn(async move {
            tenant_service::create_site(&second, "Taker", "taker", id, None, None, None).await
        });
        assert!(waits_for(pool, &run, holder, "users").await, "it waits");
        sqlx::query("UPDATE users SET access = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *first)
            .await
            .expect("the account is free to change");
        first.commit().await.unwrap();
        let made = run.await.unwrap().expect("the site is made");
        assert_eq!(made.owner_id, id, "and has the account");
        assert_eq!(profiles(pool, id).await[0].1, made.tenant.id);
    });
}

/// The profile is no newer than its account, to the second it is kept in: a
/// date rounded up would be one that has not come.
#[test]
fn a_profile_is_never_dated_ahead() {
    run_test(async {
        let (db, _, ids) = unhealed("bg11p14_ahead", 2).await;
        let pool = db.pool();
        for (id, at) in [(ids[0], 1_400_000_000.9_f64), (ids[1], 1_400_000_000.1)] {
            sqlx::query("UPDATE users SET created = to_timestamp($2) WHERE id = $1")
                .bind(id)
                .bind(at)
                .execute(pool)
                .await
                .unwrap();
            sqlx::query(HEAL).bind(id).execute(pool).await.unwrap();
            let created: i64 =
                sqlx::query_scalar("SELECT created FROM item WHERE author_id = $1 AND kind = 4")
                    .bind(id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(created, 1_400_000_000, "{at}");
        }
    });
}

/// A file may add a field to the profile type and say more of the kernel's
/// own, and may not loosen them: not by a second field of the name, nor by a
/// constraint left out or widened.
#[test]
fn an_import_loosens_none_of_the_kernels_profile_fields() {
    run_test(async {
        let app = shared_app().await;
        let stored = ItemType::find_by_type(&app.db, "profile")
            .await
            .unwrap()
            .unwrap();
        let at = |name: &str| {
            let fields = stored.settings["fields"].as_array().unwrap();
            fields.iter().position(|f| f["field_name"] == name).unwrap()
        };
        let (digest, start) = (at("digest_frequency"), at("quiet_hours_start"));
        let changed = |change: &dyn Fn(&mut Value)| {
            let mut item_type = stored.clone();
            change(&mut item_type.settings["fields"]);
            item_type
        };
        let mut refused = vec![
            (
                "a second of the name",
                changed(&|fields| {
                    let mut again = fields[start].clone();
                    again["settings"]["visibility"] = json!("public");
                    fields.as_array_mut().unwrap().push(again);
                }),
            ),
            (
                "no pattern",
                changed(&|fields| {
                    fields[start]["settings"]
                        .as_object_mut()
                        .unwrap()
                        .remove("constraints");
                }),
            ),
            (
                "a null pattern",
                changed(&|fields| {
                    fields[start]["settings"]["constraints"]["pattern"] = Value::Null;
                }),
            ),
            (
                "a wider pattern",
                changed(&|fields| {
                    fields[start]["settings"]["constraints"]["pattern"] = json!(".*");
                }),
            ),
            (
                "one more choice",
                changed(&|fields| {
                    fields[digest]["settings"]["allowed_values"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({ "key": "hourly", "label": "Hourly" }));
                }),
            ),
            (
                "any choice",
                changed(&|fields| {
                    fields[digest]["settings"]
                        .as_object_mut()
                        .unwrap()
                        .remove("allowed_values");
                }),
            ),
            (
                "several values",
                changed(&|fields| fields[digest]["cardinality"] = json!(-1)),
            ),
        ];
        refused.push((
            "a second of a site's own name",
            changed(&|fields| {
                let own = json!({ "field_name": "field_about", "label": "About",
                "field_type": { "Text": { "max_length": null } }, "required": false,
                "cardinality": 1, "settings": {} });
                fields.as_array_mut().unwrap().extend([own.clone(), own]);
            }),
        ));
        for (what, item_type) in refused {
            let entity = trovato_kernel::config_storage::ConfigEntity::ItemType(item_type);
            let error = app.state.config_storage().save(&entity).await;
            let error = format!("{:#}", error.expect_err(what));
            assert!(
                error.contains("the kernel's own") || error.contains("twice"),
                "{what}: {error}"
            );
        }
        let after = ItemType::find_by_type(&app.db, "profile")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.settings, stored.settings);
        // The type's own file, as it was exported.
        let entity = trovato_kernel::config_storage::ConfigEntity::ItemType(stored);
        let saved = app.state.config_storage().save(&entity).await;
        saved.expect("it holds what the kernel made");
    });
}

/// Every site has one type of the kind, one made later too, and its people's
/// profiles are of it. No site makes a second.
#[test]
fn a_new_site_has_its_own_profile_type() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, owner) = site(app, "bg11p14n").await;
        let shipped = SHIPPED.map(String::from).to_vec();
        assert_eq!(profile_type(&app.db, tenant).await, (false, shipped));
        one_profile(&app.db, owner, "the site's owner").await;
        on(tenant, async {
            assert!(app.state.content_types().get("profile").is_some());
            let types = ItemType::list(&app.db).await.unwrap();
            let of_kind: Vec<_> = types.iter().filter(|t| t.kind == "profile").collect();
            assert_eq!(of_kind.len(), 1);
        })
        .await;
        for (name, kind) in [("second", "profile"), ("profile", "content")] {
            let made = sqlx::query(
                "INSERT INTO site_item_type (tenant_id, type, label, kind) VALUES ($1, $2, 'x', $3)",
            )
            .bind(tenant)
            .bind(name)
            .bind(kind)
            .execute(&app.db)
            .await;
            assert!(made.is_err(), "a type {name} of the kind {kind}");
        }
    });
}

/// A site changes its profile type as any other the kernel ships: it gets a copy
/// of its own, no other site sees the change, and the kernel's six fields stay.
#[test]
fn a_sites_change_to_its_profile_type_stays_on_that_site() {
    run_test(async {
        let app = shared_app().await;
        let (one, _) = site(app, "bg11p14c").await;
        let (two, _) = site(app, "bg11p14d").await;
        let main = profile_type(&app.db, DEFAULT_TENANT_ID).await;
        let shipped = SHIPPED.map(String::from).to_vec();
        let mut longer = shipped.clone();
        longer.push("field_motto".to_string());

        let types = app.state.content_types();
        on(
            one,
            types.add_field("profile", "field_motto", "Motto", "text"),
        )
        .await
        .expect("a site adds a field to its profiles");
        assert_eq!(profile_type(&app.db, one).await, (true, longer.clone()));
        assert_eq!(profile_type(&app.db, two).await, (false, shipped.clone()));
        assert_eq!(profile_type(&app.db, DEFAULT_TENANT_ID).await, main);
        let (later, _) = site(app, "bg11p14e").await;
        assert_eq!(profile_type(&app.db, later).await, (false, shipped.clone()));
        for (tenant, has) in [(one, true), (two, false)] {
            let read = on(tenant, async { types.get("profile").unwrap() }).await;
            let has_it = read.fields.iter().any(|f| f.field_name == "field_motto");
            assert_eq!(has_it, has);
        }

        // Neither the screens nor a file take the kernel's own away.
        on(one, async {
            let gone = types.delete_field("profile", "notify_email").await;
            let told = format!("{:#}", gone.expect_err("a field of the kernel's"));
            assert!(told.contains("the kernel's own"), "{told}");
            let open = types
                .set_field_setting("profile", "notify_email", "visibility", json!("public"))
                .await;
            assert!(open.is_err(), "a field of the kernel's opened");
            let mut file = ItemType::find_by_type(&app.db, "profile")
                .await
                .unwrap()
                .unwrap();
            file.settings["fields"].as_array_mut().unwrap().remove(0);
            let entity = trovato_kernel::config_storage::ConfigEntity::ItemType(file);
            let told = format!(
                "{:#}",
                app.state
                    .config_storage()
                    .save(&entity)
                    .await
                    .expect_err("a file without one")
            );
            assert!(told.contains("the kernel's own"), "{told}");
            types
                .delete_field("profile", "field_motto")
                .await
                .expect("the site's own field goes");
        })
        .await;
        assert_eq!(profile_type(&app.db, one).await.1, shipped);

        // Put back as shipped.
        let deleted = on(one, ItemType::delete(&app.db, "profile")).await;
        assert!(deleted.unwrap());
        assert_eq!(profile_type(&app.db, one).await, (false, shipped));
    });
}

/// Two sites, one field, other choices: each person's profile is held to the type
/// of their own site.
#[test]
fn two_sites_have_profiles_of_different_fields() {
    run_test(async {
        let app = shared_app().await;
        let (one, anna) = site(app, "bg11p14f").await;
        let (two, bert) = site(app, "bg11p14g").await;
        for (tenant, town) in [(one, "Rome"), (two, "Oslo")] {
            on(tenant, async {
                let mut file = ItemType::find_by_type(&app.db, "profile")
                    .await
                    .unwrap()
                    .unwrap();
                file.settings["fields"].as_array_mut().unwrap().push(json!({
                    "field_name": "field_town", "label": "Town", "field_type": "List",
                    "required": false, "cardinality": 1,
                    "settings": { "allowed_values": [{ "key": town, "label": town }] }
                }));
                let entity = trovato_kernel::config_storage::ConfigEntity::ItemType(file);
                let saved = app.state.config_storage().save(&entity).await;
                saved.expect("a site imports its own profile type");
                app.state.content_types().reload_site(tenant).await.unwrap();
            })
            .await;
            assert!(profile_type(&app.db, tenant).await.0, "{town}");
        }
        for (tenant, id, town, other) in [(one, anna, "Rome", "Oslo"), (two, bert, "Oslo", "Rome")]
        {
            let profile = one_profile(&app.db, id, town).await;
            on(tenant, async {
                let save = async |town: &str| {
                    let fields = change(json!({ "field_town": town }));
                    app.state.items().update(profile, fields, &owner(id)).await
                };
                assert!(save(other).await.is_err(), "the other site's town");
                save(town).await.expect("the site's own town");
            })
            .await;
            let kept: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                .bind(profile)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(kept["field_town"], town);
        }
    });
}
