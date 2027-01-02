#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A second factor is required by default (B676).
//!
//! What must hold: a role with the every permission setting, a hosted site's
//! owner role and every role made after the install require a second factor
//! unless somebody turned that off; `authenticated` and `anonymous` do not; an
//! upgrade turns it on for administrators and owners and leaves every other
//! role as it was; and a server where nobody could set a factor up holds
//! nobody for a requirement that came by default, and says so.
//!
//! The shared test database has the network `administrator` role's
//! requirement turned off for every other test (`common::admin_role_without_
//! second_factor`): every test here that needs the real default makes its own
//! database or its own role through the code that makes roles.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;
#[path = "second_factor_people/mod.rs"]
mod people;

use std::process::Stdio;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{SiteLock, TestApp, defer_cleanup, run_test};
use people::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::AsyncWriteExt;
use trovato_kernel::models::UserTotp;
use trovato_kernel::secret_box::SecretBox;
use trovato_kernel::services::totp;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

const ROLE_FORM: &str = "role_form";
const SETUP_FORM: &str = "user_two_factor_setup";
const CONFIRM_FORM: &str = "user_two_factor_confirm";
/// The session key of the hold.
const HELD: &str = "second_factor_required";
/// What the warnings of a server where nobody can set a factor up say.
const NOT_ASKED: &str = "is not asked for";
/// A site address where passkeys do not work: not `https://`, not `localhost`.
const PLAIN_SITE: &str = "http://intranet.example";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

async fn required(pool: &PgPool, role: Uuid) -> bool {
    sqlx::query_scalar("SELECT requires_second_factor FROM roles WHERE id = $1")
        .bind(role)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn role_named(pool: &PgPool, name: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM roles WHERE name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("no role named {name}: {e}"))
}

async fn hold_role(pool: &PgPool, user: Uuid, role: Uuid) {
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(user)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
}

/// A role with the every permission setting made the way the kernel makes
/// one, so with whatever the kernel gives a new role, removed when the test
/// ends.
async fn administrator_role(app: &TestApp, prefix: &str) -> Uuid {
    let role = app
        .state
        .roles()
        .create_with(&common::owned_name(prefix), true)
        .await
        .unwrap();
    common::track_test_role(&app.db, role.id);
    role.id
}

fn ticked(page: &str) -> bool {
    let form = common::form_in(page, ROLE_FORM).unwrap();
    let at = form
        .find("name=\"requires_second_factor\"")
        .unwrap_or_else(|| panic!("no second factor box: {form}"));
    let from = form[..at].rfind('<').unwrap();
    let to = at + form[at..].find('>').unwrap();
    form[from..to].contains("checked")
}

async fn is_held(browser: &Browser) -> bool {
    browser.record().await.get(HELD) == Some(&json!(true))
}

/// Set up an authenticator app at the second factor page in `browser`'s
/// session: the page that confirms it, with the recovery codes.
async fn set_up_app(app: &TestApp, browser: &mut Browser, account: &Account) -> Answer {
    let page = browser.get(TWO_FACTOR).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let form = common::form_fields(&page.html, SETUP_FORM);
    let page = browser
        .post(
            &format!("{TWO_FACTOR}/setup"),
            format!("{form}&current_password={PASSWORD}"),
        )
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let row = UserTotp::find(&app.db, account.id).await.unwrap().unwrap();
    let factor = Factor {
        secret: totp::unseal_secret(&SecretBox::new(KEY), account.id, &row.secret).unwrap(),
        recovery: Vec::new(),
    };
    let form = common::form_fields(&page.html, CONFIRM_FORM);
    let done = browser
        .post(
            &format!("{TWO_FACTOR}/confirm"),
            format!("{form}&code={}", factor.code(0)),
        )
        .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.html);
    assert!(done.html.contains("two-factor-codes"), "{}", done.html);
    done
}

/// The status report's row titled `title`, from its `<tr>` to its `</tr>`.
fn status_row<'a>(page: &'a str, title: &str) -> &'a str {
    let at = page
        .find(&format!("<th scope=\"row\">{title}</th>"))
        .unwrap_or_else(|| panic!("no {title} row: {page}"));
    let start = page[..at].rfind("<tr>").unwrap();
    let end = at + page[at..].find("</tr>").unwrap();
    &page[start..end]
}

/// Where the link under the recovery codes leads, with the `/` the template
/// escapes as `&#x2F;` put back.
fn way_on(page: &str) -> String {
    let at = page
        .find("I have saved my recovery codes")
        .unwrap_or_else(|| panic!("no way on: {page}"));
    let start = page[..at].rfind("<a href=\"").unwrap() + "<a href=\"".len();
    let end = start + page[start..].find('"').unwrap();
    page[start..end].replace("&#x2F;", "/")
}

/// An app of the test's own on the database at `url`, closed when the test
/// ends. One at a time, also beside a second copy of this file: each app has a
/// pool, and the server has few connections.
async fn app_on(
    url: String,
    customize: impl FnOnce(&mut trovato_kernel::config::Config),
) -> &'static TestApp {
    let app = Box::pin(TestApp::with_config(move |config| {
        config.database_url = url;
        customize(config);
    }))
    .await;
    let pool = app.db.clone();
    defer_cleanup(move || async move { pool.close().await });
    Box::leak(Box::new(app))
}

static OWN_DATABASE: SiteLock = SiteLock::new("b676_own_database");

/// A migrated database of the test's own, dropped when the test ends.
async fn own_database(label: &str) -> String {
    OWN_DATABASE.hold().await;
    let db = common::migrated_db::migrated_scratch_db(label).await;
    let url = db.url();
    defer_cleanup(move || async move { drop(db) });
    url
}

/// No `ENCRYPTION_KEY`, and a site address where passkeys do not work.
fn nothing_possible(config: &mut trovato_kernel::config::Config) {
    config.encryption_key = None;
    config.site_url = PLAIN_SITE.to_string();
    config.runtime.site_url = PLAIN_SITE.to_string();
}

/// The same address, with an `ENCRYPTION_KEY`: an app can be set up.
fn keyed(config: &mut trovato_kernel::config::Config) {
    config.encryption_key = Some(KEY.into());
    config.site_url = PLAIN_SITE.to_string();
    config.runtime.site_url = PLAIN_SITE.to_string();
}

/// A `trovato` command on `database_url`, with a clean environment so that
/// the developer's `.env` cannot leak in, and no `ENCRYPTION_KEY`.
fn trovato(database_url: &str, work: &std::path::Path) -> tokio::process::Command {
    let root = common::project_root();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"));
    cmd.env_clear()
        .current_dir(work)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
        .env(
            "REDIS_URL",
            std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string()),
        )
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.join("uploads"))
        .env("THEMES_DIR", work.join("themes"))
        .env("PLUGINS_DIR", work.join("plugins"))
        .env("COOKIE_SECURE", "never")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Run `trovato <args>` to completion with `stdin`: whether it succeeded and
/// everything it wrote.
async fn run_trovato(database_url: &str, args: &[&str], stdin: &str) -> (bool, String) {
    let work = tempfile::tempdir().unwrap();
    let mut child = trovato(database_url, work.path())
        .args(args)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).await.unwrap();
    drop(input);
    let out = child.wait_with_output().await.unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// A database with every kernel migration run on it from empty, as a new
/// install has: a copy of the template this process migrated once, which no
/// fixture has touched (`common::admin_role_without_second_factor` runs only
/// where a `TestApp` is built).
async fn fresh_database(label: &str) -> ScratchDb {
    trovato_kernel::tls::install_crypto_provider();
    common::migrated_db::migrated_scratch_db(label).await
}

// ---------------------------------------------------------------------------
// New installs and upgrades
// ---------------------------------------------------------------------------

/// `trovato install` makes an administrator whose role requires a second
/// factor; `authenticated` and `anonymous` do not. Without `ENCRYPTION_KEY` the
/// installer says what to set, and never prints a key.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_install_requires_a_factor_of_its_administrator_and_not_of_members() {
    let db = fresh_database("b676_fresh").await;
    let (ok, said) = run_trovato(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "first_admin",
            "--admin-mail",
            "first@example.com",
            "--admin-password-stdin",
            "--site-name",
            "Fresh",
        ],
        "b676-install-password-1\n",
    )
    .await;
    assert!(ok, "{said}");
    let pool = db.pool();
    let roles: Vec<(String, bool)> = sqlx::query_as(
        "SELECT r.machine_name, r.requires_second_factor FROM roles r \
         JOIN user_roles ur ON ur.role_id = r.id JOIN users u ON u.id = ur.user_id \
         WHERE u.name = 'first_admin' AND r.is_admin",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(!roles.is_empty(), "the administrator holds no admin role");
    for (role, required) in &roles {
        assert!(
            required,
            "the administrator's role {role} does not require a factor"
        );
    }
    for built_in in ["anonymous", "authenticated"] {
        let required: bool = sqlx::query_scalar(
            "SELECT requires_second_factor FROM roles WHERE machine_name = $1 \
             AND tenant_id IS NULL",
        )
        .bind(built_in)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!required, "{built_in} requires a factor");
    }
    assert!(said.contains("ENCRYPTION_KEY"), "{said}");
    assert!(said.contains("openssl rand -hex 32"), "{said}");
}

/// An upgrade turns the requirement on for every role with the every
/// permission setting and every site's owner role, and leaves every other
/// role, `authenticated` on the network and on the site included, as it was.
#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_requires_a_factor_of_administrators_and_site_owners_only() {
    trovato_kernel::tls::install_crypto_provider();
    let db = ScratchDb::create("b676_upgrade").await;
    let pool = db.pool();
    let all: Vec<_> = trovato_kernel::db::migrator().iter().cloned().collect();
    // Every migration before the one that makes the requirement the default;
    // on a branch without it, every migration.
    let ours = all
        .iter()
        .find(|m| m.description.contains("second factor by default"))
        .map(|m| m.version);
    let before: Vec<_> = all
        .iter()
        .filter(|m| ours.is_none_or(|v| m.version < v))
        .cloned()
        .collect();
    let mut lock = trovato_kernel::migrate::MigrationLock::acquire(pool)
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(
        &mut lock,
        &sqlx::migrate::Migrator::with_migrations(before),
    )
    .await
    .unwrap();
    lock.release().await.unwrap();

    // What a site running the release before has.
    let editor = Uuid::now_v7();
    let operators = Uuid::now_v7();
    let strict = Uuid::now_v7();
    for (id, name, is_admin, required) in [
        (editor, "editor", false, false),
        (operators, "operators", true, false),
        (strict, "strict", false, true),
    ] {
        sqlx::query(
            "INSERT INTO roles (id, machine_name, name, is_admin, requires_second_factor) \
             VALUES ($1, $2, $2, $3, $4)",
        )
        .bind(id)
        .bind(name)
        .bind(is_admin)
        .bind(required)
        .execute(pool)
        .await
        .unwrap();
    }
    let site = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'club', 'club')")
        .bind(site)
        .execute(pool)
        .await
        .unwrap();
    let owner = Uuid::now_v7();
    let author = Uuid::now_v7();
    for (id, name, is_admin) in [(owner, "owner", true), (author, "author", false)] {
        sqlx::query(
            "INSERT INTO roles (id, name, tenant_id, local_name, machine_name, is_admin) \
             VALUES ($1, $2 || '@' || $3::text, $3, $2, $2, $4)",
        )
        .bind(id)
        .bind(name)
        .bind(site)
        .bind(is_admin)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE roles SET requires_second_factor = false")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE roles SET requires_second_factor = true WHERE id = $1")
        .bind(strict)
        .execute(pool)
        .await
        .unwrap();

    trovato_kernel::db::run_migrations(pool).await.unwrap();

    let administrator: Uuid = sqlx::query_scalar(
        "SELECT id FROM roles WHERE machine_name = 'administrator' AND tenant_id IS NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(required(pool, administrator).await, "administrator");
    assert!(
        required(pool, operators).await,
        "another administrator role"
    );
    assert!(required(pool, owner).await, "the site's owner");
    assert!(
        !required(pool, editor).await,
        "an existing editor role changed"
    );
    assert!(
        required(pool, strict).await,
        "a role ticked by hand changed"
    );
    assert!(
        !required(pool, author).await,
        "the site's author role changed"
    );
    let members: Vec<bool> = sqlx::query_scalar(
        "SELECT requires_second_factor FROM roles \
         WHERE machine_name IN ('authenticated', 'anonymous', 'system')",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(members.len() >= 4, "{members:?}");
    assert!(members.iter().all(|r| !r), "{members:?}");
}

/// A new site's owner role requires a second factor; its authors, moderators
/// and members do not.
#[test]
fn a_new_sites_owner_role_requires_a_factor() {
    run_test(async {
        let app = app();
        let machine = common::owned_name("b676site").replace('_', "-");
        let owner = common::owned_name("b676_owner");
        let created = trovato_kernel::services::tenant_service::create_site_with_new_owner(
            &app.db,
            "Club",
            &machine,
            &owner,
            &format!("{owner}@b676.invalid"),
            None,
            None,
            None,
        )
        .await
        .expect("create site");
        let tenant = created.tenant.id;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM roles WHERE tenant_id = $1",
                "DELETE FROM users WHERE tenant_id = $1",
                "DELETE FROM tenant_domain WHERE tenant_id = $1",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
            }
        });
        let roles: Vec<(String, bool)> = sqlx::query_as(
            "SELECT machine_name, requires_second_factor FROM roles WHERE tenant_id = $1 \
             ORDER BY machine_name",
        )
        .bind(tenant)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let of = |name: &str| {
            roles
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("no {name}: {roles:?}"))
                .1
        };
        assert!(of("owner"), "{roles:?}");
        for member in [
            "author",
            "moderator",
            "authenticated",
            "anonymous",
            "system",
        ] {
            assert!(!of(member), "{member}: {roles:?}");
        }
    });
}

// ---------------------------------------------------------------------------
// The form
// ---------------------------------------------------------------------------

/// The form for a new role starts with the box ticked, and saving it so makes
/// a role that requires a factor; a role saved with it unticked does not, and
/// its edit form shows it unticked.
#[test]
fn the_new_role_form_starts_ticked_and_an_unticked_role_stays_off() {
    run_test(async {
        let app = app();
        let admin = Account::on(app, "b676_form", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let add = "/admin/people/roles/add";

        // What the browser sends back: the form's own fields, the hidden one
        // that says what the box showed among them.
        let fields = |page: &str| {
            let form = common::form_in(page, ROLE_FORM).unwrap();
            let shown = common::input_value_in(form, "requires_second_factor_shown")
                .unwrap_or_else(|| "0".to_string());
            format!(
                "{}&requires_second_factor_shown={shown}",
                common::form_fields(page, ROLE_FORM)
            )
        };

        let page = boss.get(add).await.html;
        assert!(ticked(&page), "the box starts unticked");
        let fields_now = fields(&page);
        let kept = common::owned_name("b676kept");
        boss.post(
            add,
            format!("{fields_now}&name={kept}&requires_second_factor=1"),
        )
        .await
        .goes_to("/admin/people/roles");
        let kept = role_named(&app.db, &kept).await;
        common::track_test_role(&app.db, kept);
        assert!(required(&app.db, kept).await);

        let page = boss.get(add).await.html;
        let fields_now = fields(&page);
        let off = common::owned_name("b676off");
        boss.post(add, format!("{fields_now}&name={off}"))
            .await
            .goes_to("/admin/people/roles");
        let off = role_named(&app.db, &off).await;
        common::track_test_role(&app.db, off);
        assert!(
            !required(&app.db, off).await,
            "an unticked role requires a factor"
        );
        let page = boss
            .get(&format!("/admin/people/roles/{off}/edit"))
            .await
            .html;
        assert!(!ticked(&page), "{page}");
    });
}

// ---------------------------------------------------------------------------
// Signing in
// ---------------------------------------------------------------------------

/// An administrator with no factor, whose role requires one by default, signs
/// in, is held on the pages that set one up, sets up an app there, and goes on
/// to the page they wanted.
#[test]
fn a_held_administrator_sets_up_an_app_and_goes_on_to_the_page_they_wanted() {
    run_test(async {
        let app = app();
        let account = Account::on(app, "b676_held", false).await;
        let role = administrator_role(app, "b676held").await;
        hold_role(&app.db, account.id, role).await;

        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "&destination=%2Fadmin")
            .await
            .goes_to(TWO_FACTOR);
        assert!(is_held(&browser).await, "not held");
        // Anything else leads back to the setup page.
        browser.get("/admin").await.goes_to(TWO_FACTOR);

        let page = browser.get(TWO_FACTOR).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        assert!(
            page.html.contains("authenticator app"),
            "the page does not say what is needed: {}",
            page.html
        );
        let done = set_up_app(app, &mut browser, &account).await;
        assert!(!is_held(&browser).await, "still held");
        // The way on, the link under the recovery codes, is the page they
        // asked for.
        assert_eq!(way_on(&done.html), "/admin");
        let admin = browser.get("/admin").await;
        assert_eq!(admin.status, StatusCode::OK, "{}", admin.html);
    });
}

/// A hold that ends without an app (here no role requires a factor any more)
/// forgets the page the session asked for: an app set up later in the same
/// session leads back to the second factor page, not there.
#[test]
fn a_hold_that_ends_otherwise_forgets_where_it_was_going() {
    run_test(async {
        let app = app();
        let account = Account::on(app, "b676_gone", false).await;
        let role = administrator_role(app, "b676gone").await;
        hold_role(&app.db, account.id, role).await;

        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "&destination=%2Fadmin%2Fpeople")
            .await
            .goes_to(TWO_FACTOR);
        assert!(is_held(&browser).await, "not held");
        sqlx::query("UPDATE roles SET requires_second_factor = false WHERE id = $1")
            .bind(role)
            .execute(&app.db)
            .await
            .unwrap();
        // The next visit lets the session go, and sends it home.
        browser.get(TWO_FACTOR).await.goes_to("/");
        assert!(!is_held(&browser).await, "still held");

        let done = set_up_app(app, &mut browser, &account).await;
        assert_eq!(way_on(&done.html), TWO_FACTOR);
    });
}

/// With no `ENCRYPTION_KEY` and no address where passkeys work, a requirement
/// that came by default holds nobody, and the status report, the admin pages
/// and the log say so. With the key set the same account is held at its next
/// sign in. A requirement somebody ticked by hand still holds, as before.
#[test]
fn where_no_factor_can_be_set_up_a_default_holds_nobody_and_says_so() {
    run_test(async {
        let url = own_database("b676_plain").await;
        let plain = app_on(url.clone(), nothing_possible).await;
        let account = Account::on(plain, "b676_plain", false).await;
        let role = administrator_role(plain, "b676plain").await;
        assert!(
            required(&plain.db, role).await,
            "the new role has no default"
        );
        hold_role(&plain.db, account.id, role).await;

        let mut browser = Browser::new(plain);
        browser
            .sign_in(&account.name, PASSWORD, "&destination=%2Fadmin")
            .await
            .goes_to("/admin");
        assert!(!is_held(&browser).await);
        let admin = browser.get("/admin").await;
        assert_eq!(admin.status, StatusCode::OK, "{}", admin.html);
        assert!(admin.html.contains(NOT_ASKED), "no message: {}", admin.html);
        assert!(admin.html.contains("ENCRYPTION_KEY"), "{}", admin.html);
        let report = browser.get("/admin/reports/status").await;
        assert_eq!(report.status, StatusCode::OK, "{}", report.html);
        // Its own row says so, not only the message every admin page has.
        let row = status_row(&report.html, "Second factor");
        assert!(row.contains("Not asked for"), "{row}");
        assert!(row.contains("badge--error"), "{row}");
        assert!(row.contains(NOT_ASKED), "{row}");
        // The installer's last page says so too, and promises no setup.
        let done = browser.get("/install/complete").await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        assert!(done.html.contains(NOT_ASKED), "{}", done.html);
        assert!(!done.html.contains("you will be asked"), "{}", done.html);

        // A requirement ticked by hand on an existing role holds as it did.
        let ticked_by_hand = Account::on(plain, "b676_byhand", false).await;
        let strict = common::create_test_role(plain, &common::owned_name("b676strict")).await;
        sqlx::query("UPDATE roles SET requires_second_factor = true WHERE id = $1")
            .bind(strict)
            .execute(&plain.db)
            .await
            .unwrap();
        hold_role(&plain.db, ticked_by_hand.id, strict).await;
        let mut other = Browser::new(plain);
        other
            .sign_in(&ticked_by_hand.name, PASSWORD, "")
            .await
            .goes_to(TWO_FACTOR);

        // The moment a factor can be set up, the default holds.
        let with_key = app_on(url, keyed).await;
        let mut browser = Browser::new(with_key);
        browser
            .sign_in(&account.name, PASSWORD, "&destination=%2Fadmin")
            .await
            .goes_to(TWO_FACTOR);
        assert!(is_held(&browser).await);
    });
}

/// The warning in the log at startup, from `trovato serve` itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_where_no_factor_can_be_set_up_warns_at_startup() {
    trovato_kernel::tls::install_crypto_provider();
    let db = common::migrated_db::migrated_scratch_db("b676_serve").await;
    let work = tempfile::tempdir().unwrap();
    let mut child = trovato(&db.url(), work.path())
        .arg("serve")
        .env("PORT", "0")
        .env("RUST_LOG", "warn,trovato=info")
        .env("SITE_URL", PLAIN_SITE)
        .env("CRON_INTERVAL_SECS", "0")
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = tokio::io::BufReader::new(stdout);
    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        use tokio::io::AsyncBufReadExt;
        let mut raw = Vec::new();
        let read = tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            lines.read_until(b'\n', &mut raw),
        )
        .await;
        match read {
            Ok(Ok(n)) if n > 0 => {}
            _ => break,
        }
        let line = String::from_utf8_lossy(&raw).to_string();
        seen.push_str(&line);
        if line.contains("Server listening") {
            break;
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
    assert!(seen.contains("Server listening"), "{seen}");
    let warning = seen
        .lines()
        .find(|l| l.contains(NOT_ASKED))
        .unwrap_or_else(|| panic!("no warning at startup: {seen}"));
    assert!(warning.contains("WARN"), "{warning}");
    assert!(warning.contains("ENCRYPTION_KEY"), "{warning}");
}

/// The warning at startup names every place a requirement by default goes
/// unasked: not only `SITE_URL`, but each hosted site whose own domain is not
/// an address where passkeys work, on a network with no `ENCRYPTION_KEY`
/// whose own address has them.
#[test]
fn the_startup_warning_names_a_site_where_no_factor_can_be_set_up() {
    use trovato_kernel::middleware::TenantResolution;
    const NETWORK: &str = "network.b676.invalid";
    const SITES: &str = "sites.b676.invalid";
    run_test(async {
        let url = own_database("b676_sites").await;
        let network = app_on(url, |config| {
            config.encryption_key = None;
            config.runtime.tenant_resolution = TenantResolution::Host;
            config.runtime.network_host = Some(NETWORK.to_string());
            config.runtime.base_domain = Some(SITES.to_string());
            config.site_url = format!("https://{NETWORK}");
            config.runtime.site_url = format!("https://{NETWORK}");
        })
        .await;
        let unasked = trovato_kernel::services::second_factor::unasked_anywhere(&network.state)
            .await
            .unwrap();
        assert!(
            unasked.is_empty(),
            "passkeys work on the network: {unasked:?}"
        );

        let machine = common::owned_name("b676club").replace('_', "-");
        trovato_kernel::services::tenant_service::create_site_with_new_owner(
            &network.db,
            "Club",
            &machine,
            "owner",
            &format!("owner@{machine}.invalid"),
            Some(SITES),
            Some(NETWORK),
            None,
        )
        .await
        .expect("create site");
        network
            .state
            .tenant_domains()
            .reload_from_db(&network.db)
            .await
            .unwrap();
        let unasked = trovato_kernel::services::second_factor::unasked_anywhere(&network.state)
            .await
            .unwrap();
        assert_eq!(unasked, vec![machine], "{unasked:?}");
    });
}

// ---------------------------------------------------------------------------
// Every way of making a role
// ---------------------------------------------------------------------------

/// A role added through the JSON API and over MCP (a proposal a person
/// applies) gets the same default as one added at the form.
#[test]
fn a_role_made_through_the_api_or_mcp_gets_the_default() {
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;
    use rmcp::transport::StreamableHttpClientTransport;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
    use trovato_kernel::auth_scope::TokenGrant;
    use trovato_kernel::models::api_token::ApiToken;
    run_test(async {
        let app = app();
        let admin = Account::on(app, "b676_api", true).await;
        let raw = common::tool_token(app, admin.id).await;
        let label = common::owned_name("b676api");
        let (status, body) =
            common::call_tool(app, &raw, "role_create", json!({ "label": label })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let by_api = role_named(&app.db, &label).await;
        common::track_test_role(&app.db, by_api);
        assert!(
            required(&app.db, by_api).await,
            "made through the API: {body}"
        );
        // Deleting it takes the requirement away, which is an administrator's
        // at the role's form: not a token's, nor a delegated manager's, even
        // though it came by default and the role grants nothing.
        let (status, answer) =
            common::call_tool(app, &raw, "role_delete", json!({ "id": by_api })).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert!(required(&app.db, by_api).await, "deleted by a token");
        let (_, cookies) = common::user_holding(
            app,
            "b676lesser",
            &["administer users", "access administration pages"],
        )
        .await;
        let mut lesser = Browser::new(app);
        lesser.cookies = cookies;
        let delete = format!("/admin/people/roles/{by_api}/delete");
        let list = lesser.get("/admin/people/roles").await.html;
        assert!(!list.contains(&delete), "{list}");
        let refused = lesser.get(&delete).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.html);

        // The role the service returns says what its row says, made with the
        // default and given every permission later alike.
        let roles = app.state.roles();
        let made = roles
            .create_with(&common::owned_name("b676same"), false)
            .await
            .unwrap();
        common::track_test_role(&app.db, made.id);
        let promoted = roles
            .create_role_requiring(
                None,
                &common::owned_name("b676promoted"),
                false,
                Some(false),
            )
            .await
            .unwrap();
        common::track_test_role(&app.db, promoted.id);
        let promoted = roles
            .update_with(promoted.id, &promoted.name, Some(true))
            .await
            .unwrap()
            .unwrap();
        for returned in [made, promoted] {
            let stored = trovato_kernel::models::Role::find_by_id(&app.db, returned.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (
                    returned.requires_factor(),
                    returned.second_factor_by_default
                ),
                (true, true),
                "{returned:?}"
            );
            assert_eq!(
                (stored.requires_factor(), stored.second_factor_by_default),
                (true, true),
                "{stored:?}"
            );
        }

        // Over MCP, a write is a proposal; the person who applies it makes it.
        let served = app.serve().await;
        let (row, mcp_raw) = ApiToken::create(
            &app.db,
            admin.id,
            "b676 mcp",
            &TokenGrant::full().apply(true),
        )
        .await
        .unwrap();
        let pool = app.db.clone();
        let user = admin.id;
        defer_cleanup(move || async move {
            let _ = ApiToken::delete(&pool, row.id, user).await;
        });
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", served.base_url))
                .auth_header(mcp_raw),
        );
        let client = ().serve(transport).await.expect("the client initializes");
        let label = common::owned_name("b676mcp");
        let result = client
            .call_tool(CallToolRequestParams::new("role_create").with_arguments(
                serde_json::Map::from_iter([("label".to_string(), json!(label))]),
            ))
            .await
            .expect("tools/call");
        let _ = client.cancel().await;
        let receipt = result.structured_content.expect("a receipt");
        let proposal = receipt["proposal_id"].as_str().expect("a proposal id");
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let page = boss.get(&format!("/admin/proposals/{proposal}")).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        let form = common::form_fields(&page.html, "proposal_apply_form");
        let applied = boss
            .post(&format!("/admin/proposals/{proposal}/apply"), form)
            .await;
        assert!(applied.status.is_redirection(), "{}", applied.html);
        let by_mcp = role_named(&app.db, &label).await;
        common::track_test_role(&app.db, by_mcp);
        assert!(required(&app.db, by_mcp).await, "made over MCP");
    });
}

/// `trovato site role add` gives a site's new role the default, and leaves a
/// role it only adds permissions to as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_role_made_on_the_command_line_gets_the_default() {
    trovato_kernel::tls::install_crypto_provider();
    let db = common::migrated_db::migrated_scratch_db("b676_cli").await;
    let pool = db.pool();
    let site = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'club', 'club')")
        .bind(site)
        .execute(pool)
        .await
        .unwrap();
    // The two commands touch different roles, so they run at once.
    let url = db.url();
    let add = |role: &'static str| {
        let url = url.clone();
        async move {
            run_trovato(
                &url,
                &[
                    "site",
                    "role",
                    "add",
                    "club",
                    role,
                    "--permission",
                    "access content",
                ],
                "",
            )
            .await
        }
    };
    let ((ok, said), (members_ok, members_said)) =
        tokio::join!(add("stewards"), add("authenticated"));
    assert!(ok, "{said}");
    assert!(members_ok, "{members_said}");
    let stewards: bool = sqlx::query_scalar(
        "SELECT requires_second_factor FROM roles WHERE tenant_id = $1 \
         AND machine_name = 'stewards'",
    )
    .bind(site)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(stewards, "a role made on the command line has no default");
    // Adding to the site's `authenticated` makes no role and changes nothing.
    let members: bool = sqlx::query_scalar(
        "SELECT requires_second_factor FROM roles WHERE tenant_id = $1 \
         AND machine_name = 'authenticated'",
    )
    .bind(site)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!members);
}

/// A role a config import creates gets the default when its file does not
/// say; an explicit `false` stays off, also after a second import; and a file
/// that does not say leaves a stored role as it is.
#[test]
fn a_config_import_gives_a_new_role_the_default_and_keeps_an_explicit_false() {
    use trovato_kernel::config_storage::yaml::import_config;
    run_test(async {
        // The shared app: its roles have names of the test's own, removed when it ends.
        let app = app();
        // An import keeps an active administrator on the site, and the shared
        // database may have none of another test's: this one is the test's own.
        let _admin = Account::on(app, "b676_importer", true).await;
        let (unsaid_name, plain_name) = (
            common::owned_name("b676unsaid"),
            common::owned_name("b676plain"),
        );
        let storage = app.config_storage().as_ref();
        let import = async |id: Uuid, text: String| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(format!("role.{id}.yml")), text).unwrap();
            import_config(storage, &app.db, dir.path(), false)
                .await
                .unwrap();
        };

        let unsaid = Uuid::now_v7();
        common::track_test_role(&app.db, unsaid);
        import(
            unsaid,
            format!("id: {unsaid}\nmachine_name: {unsaid_name}\nlabel: {unsaid_name}\n"),
        )
        .await;
        assert!(
            required(&app.db, unsaid).await,
            "a new role from a file has no default"
        );

        let off = Uuid::now_v7();
        common::track_test_role(&app.db, off);
        let text = format!(
            "id: {off}\nmachine_name: {plain_name}\nlabel: {plain_name}\nrequires_second_factor: false\n"
        );
        import(off, text.clone()).await;
        assert!(
            !required(&app.db, off).await,
            "an explicit false was not kept"
        );
        import(off, text).await;
        assert!(
            !required(&app.db, off).await,
            "a second import turned it on"
        );
        // A file that does not say leaves the stored role as it is.
        import(
            off,
            format!("id: {off}\nmachine_name: {plain_name}\nlabel: {plain_name}\n"),
        )
        .await;
        assert!(
            !required(&app.db, off).await,
            "a file that does not say turned it on"
        );
    });
}

/// A JSON sign in as an administrator held for a factor gets the answer
/// documented for a held account, and an API token is not held.
#[test]
fn a_json_sign_in_is_held_and_a_token_is_not() {
    run_test(async {
        let app = app();
        let account = Account::on(app, "b676_json", false).await;
        let role = administrator_role(app, "b676json").await;
        hold_role(&app.db, account.id, role).await;

        let mut browser = Browser::new(app);
        let answer = browser
            .post_json(
                JSON_LOGIN,
                json!({ "username": account.name, "password": PASSWORD }),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert!(is_held(&browser).await, "{}", answer.html);
        let refused = browser
            .send(
                Request::get("/api/v1/items")
                    .header(header::ACCEPT, "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.html);
        let body: Value = refused.json();
        assert_eq!(
            body["code"].as_str().or(body["error"]["code"].as_str()),
            Some("second_factor_setup_required"),
            "{body}"
        );

        let raw = common::tool_token(app, account.id).await;
        let (status, body) = common::call_tool(app, &raw, "content_type_list", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    });
}
