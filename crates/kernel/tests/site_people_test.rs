#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's owner manages the site's own people, and a sign in lock can be
//! cleared (BG138).
//!
//! On a site's own host `/admin/people` is open to holders of `administer
//! site members`: they list, add, edit, block and delete the site's accounts
//! and give or take the site's roles. An account of another site or of the
//! network answers like one that does not exist. A site keeps at least one
//! active owner. A sign in lock is shown, and cleared by Unlock, by `trovato
//! user unlock` and by setting a new password.
//!
//! Every request goes through the whole stack, the two rate limit layers
//! included, because the `login` bucket is one of the two things that refuse
//! somebody who has just typed five wrong passwords.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app, once for every
//! test here, and removes every site and account it makes.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::smtp_sink::SmtpSink;
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateUser, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg138-people.invalid";
const BASE_DOMAIN: &str = "bg138-people.invalid";
const PASSWORD: &str = "test-password-123";
const NEW_PASSWORD: &str = "another-password-456";

const USER_FORM: &str = "user_form";
const DELETE_FORM: &str = "user_delete_form";
const CANCEL_FORM: &str = "user_cancel_form";
const UNLOCK_FORM: &str = "user_unlock_form";
const RESET_FORM: &str = "user_password_reset_form";

struct Fixture {
    app: TestApp,
    mail: SmtpSink,
}

static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let mail = SmtpSink::start().await;
                let port = mail.port;
                let app = TestApp::with_rate_limits(|config| {
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    // A public address, or the kernel sends no account mail.
                    config.site_url = format!("https://{NETWORK_HOST}");
                    config.smtp_host = Some("127.0.0.1".to_string());
                    config.smtp_port = port;
                    config.smtp_encryption = "none".to_string();
                })
                .await;
                Fixture { app, mail }
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

fn app() -> &'static TestApp {
    &fixture().app
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

// ---------------------------------------------------------------------------
// Sites and accounts
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// A site owned by a new account `owner` with [`PASSWORD`], removed with its
/// accounts when the test ends.
async fn seed_site(label: &str) -> Site {
    let app = app();
    let machine = format!("{label}-{}", suffix());
    let created = tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        "owner",
        &format!("owner-{machine}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{host} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host,
        tenant,
        machine,
        owner: created.owner_id,
    }
}

/// An account of `site` holding `roles`, with [`PASSWORD`].
async fn person(site: &Site, name: &str, roles: &[&str]) -> User {
    let app = app();
    let user = tenant_scope::scope(
        scope_of(site.tenant),
        User::create(
            &app.db,
            CreateUser {
                name: name.to_string(),
                password: PASSWORD.to_string(),
                mail: format!("{name}-{}@{BASE_DOMAIN}", site.machine),
                display_name: String::new(),
            },
        ),
    )
    .await
    .expect("create the account");
    if !roles.is_empty() {
        site_roles::add_member(&app.db, &site.machine, name, roles)
            .await
            .expect("give the roles");
    }
    user
}

/// A network account, removed when the test ends.
async fn network_account(tag: &str, admin: bool) -> User {
    let app = app();
    let name = common::username(tag);
    let mail = format!("{name}@{BASE_DOMAIN}");
    if admin {
        app.create_test_admin(&name, PASSWORD, &mail).await;
    } else {
        app.create_test_user(&name, PASSWORD, &mail).await;
    }
    let user = User::find_by_name(&app.db, &name)
        .await
        .unwrap()
        .expect("the account exists");
    let (db, id) = (app.db.clone(), user.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    user
}

/// The row as it is stored, to compare before and after.
async fn row(id: Uuid) -> Option<String> {
    sqlx::query_scalar(
        "SELECT concat_ws('|', u.name, u.mail, u.status, u.pass, \
             (SELECT string_agg(role_id::text, ',' ORDER BY role_id) \
              FROM user_tenant_role WHERE user_id = u.id), \
             (SELECT string_agg(role_id::text, ',' ORDER BY role_id) \
              FROM user_roles WHERE user_id = u.id), \
             (SELECT count(*) FROM password_reset_tokens WHERE user_id = u.id)) \
         FROM users u WHERE u.id = $1",
    )
    .bind(id)
    .fetch_optional(&app().db)
    .await
    .expect("read the account")
}

async fn role_id(site: &Site, name: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
        .bind(site.tenant)
        .bind(name)
        .fetch_one(&app().db)
        .await
        .expect("the site has the role")
}

async fn roles_of(site: &Site, user: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT r.machine_name FROM user_tenant_role utr JOIN roles r ON r.id = utr.role_id \
         WHERE utr.tenant_id = $1 AND utr.user_id = $2 ORDER BY r.machine_name",
    )
    .bind(site.tenant)
    .bind(user)
    .fetch_all(&app().db)
    .await
    .expect("the account's roles")
}

async fn account_on(site: &Site, name: &str) -> Option<User> {
    tenant_scope::scope(scope_of(site.tenant), User::find_by_name(&app().db, name))
        .await
        .expect("look up the account")
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser: a host, an address of their own and their cookies.
struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,
    body: String,
}

impl Browser {
    /// Nobody signed in, on `host`, at an address no other test uses.
    fn anonymous(host: &str) -> Self {
        Self {
            host: host.to_string(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    async fn sign_in(host: &str, name: &str) -> Self {
        let mut browser = Self::anonymous(host);
        let response = browser.try_sign_in(name, PASSWORD).await;
        assert_eq!(response.0, StatusCode::OK, "sign {name} in on {host}");
        browser.cookies = response.1;
        browser
    }

    /// One attempt to sign in: the status and the cookies.
    async fn try_sign_in(&self, name: &str, password: &str) -> (StatusCode, String) {
        let response = app()
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, &self.host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &self.ip)
                    .body(Body::from(
                        json!({ "username": name, "password": password }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        (response.status(), extract_cookies(&response))
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        let response = app()
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("x-forwarded-for", &self.ip)
                    .header("accept", "text/html")
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .expect("read body");
        Answer {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(Request::get(path), String::new()).await
    }

    async fn page(&self, path: &str) -> String {
        let answer = self.get(path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        answer.body
    }

    async fn post(&self, path: &str, body: String) -> Answer {
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }

    /// Open `page` and post its form `form_id` to `action` with `fields`.
    async fn submit(&self, page: &str, form_id: &str, action: &str, fields: &str) -> Answer {
        let html = self.page(page).await;
        let mut body = form_fields(&html, form_id);
        if !fields.is_empty() {
            body.push('&');
            body.push_str(fields);
        }
        self.post(action, body).await
    }

    /// Save the edit form of `user` with these values.
    async fn save(&self, user: &User, active: bool, roles: &[Uuid], more: &str) -> Answer {
        let path = format!("/admin/people/{}/edit", user.id);
        let fields = edit_fields(&user.name, &user.mail, active, roles) + more;
        self.submit(&path, USER_FORM, &path, &fields).await
    }
}

fn edit_fields(name: &str, mail: &str, active: bool, roles: &[Uuid]) -> String {
    let mut fields = format!("name={}&mail={}&display_name=", enc(name), enc(mail));
    if active {
        fields.push_str("&status=1");
    }
    for role in roles {
        fields.push_str(&format!("&role_{role}=1"));
    }
    fields
}

fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

/// Whether sign in as `typed` is locked for `browser`'s address on `tenant`.
async fn locked(tenant: Uuid, typed: &str, browser: &Browser) -> bool {
    tenant_scope::scope(
        scope_of(tenant),
        app().state.lockout().is_locked(typed, &browser.ip),
    )
    .await
    .expect("read the lock")
}

/// Somebody at a new address who types `typed` with five wrong passwords and
/// is then locked out: the right one is refused too.
async fn lock(site_host: &str, tenant: Uuid, typed: &str) -> Browser {
    let browser = Browser::anonymous(site_host);
    for _ in 0..5 {
        let (status, _) = browser.try_sign_in(typed, "not-the-password-0").await;
        assert_ne!(status, StatusCode::OK);
    }
    assert!(
        locked(tenant, typed, &browser).await,
        "five wrong passwords lock {typed}"
    );
    // The lock itself refuses, not only the `login` bucket: with the bucket
    // emptied the right password is still refused.
    let spent = app()
        .state
        .rate_limiter()
        .get_count("login", &browser.ip)
        .await
        .unwrap();
    app()
        .state
        .rate_limiter()
        .reset("login", &browser.ip)
        .await
        .unwrap();
    let (status, _) = browser.try_sign_in(typed, PASSWORD).await;
    assert_ne!(status, StatusCode::OK, "the right password is refused");
    // And the bucket is put back as five attempts left it.
    for _ in 1..spent {
        let _ = app().state.rate_limiter().check("login", &browser.ip).await;
    }
    browser
}

/// Run the `trovato` binary: its exit code and everything it printed.
async fn cli(args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run trovato");
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// The first password reset link mailed to `address`: its host and its path.
async fn mailed_link(address: &str) -> (String, String) {
    let stats = app().deliver_mail_to(&[address]).await;
    assert!(
        stats.sent >= 1,
        "no mail was queued for {address}: {stats:?}"
    );
    let message = fixture()
        .mail
        .messages()
        .into_iter()
        .rfind(|m| m.recipients.iter().any(|r| r == address))
        .expect("the mail arrived");
    // Undo the quoted printable line folding, so a long link is one word.
    let text = message
        .data
        .replace("=\r\n", "")
        .replace("=\n", "")
        .replace("=3D", "=");
    let at = text
        .find("/user/password-reset/")
        .unwrap_or_else(|| panic!("no link in {text}"));
    let scheme = text[..at].rfind("://").expect("an absolute link") + 3;
    let host = text[scheme..at].to_string();
    let path = text[at..]
        .split(|c: char| c.is_whitespace() || c == '"' || c == '<')
        .next()
        .unwrap()
        .to_string();
    (host, path)
}

// ---------------------------------------------------------------------------
// 1. The owner's People section
// ---------------------------------------------------------------------------

/// A's owner lists, searches, adds, edits, blocks, unblocks and deletes A's
/// accounts and changes their roles. The account added gets its mail, and the
/// link in it opens on A.
#[test]
fn an_owner_manages_the_accounts_of_their_own_site() {
    run_test(async {
        let a = seed_site("bg138a").await;
        let b = seed_site("bg138b").await;
        let alice = person(&a, "alice", &["author"]).await;
        let alice_b = person(&b, "alice", &["author"]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;

        // List and search: A's accounts, never B's of the same name.
        let list = owner.page("/admin/people").await;
        assert!(list.contains(&alice.mail), "{list}");
        assert!(!list.contains(&alice_b.mail) && !list.contains(&b.owner.to_string()));
        assert!(!list.contains(&alice_b.id.to_string()));
        assert!(
            !list.contains(&format!("@{}", a.tenant)),
            "a role shows its label"
        );
        let author = role_id(&a, "author").await;
        let holders = owner.page(&format!("/admin/people?role={author}")).await;
        assert!(holders.contains(&alice.mail));
        assert!(!holders.contains(&format!("/admin/people/{}/edit", a.owner)));

        // Add, with a role and the welcome mail.
        let moderator = role_id(&a, "moderator").await;
        let mail = format!("carol-{}@{BASE_DOMAIN}", a.machine);
        let form = owner.page("/admin/people/add").await;
        for implicit in ["anonymous", "authenticated", "system"] {
            assert!(
                !form.contains(&role_id(&a, implicit).await.to_string()),
                "{implicit} is offered"
            );
        }
        assert!(
            form.contains("/admin/people/permissions"),
            "what each role may do is a page of theirs"
        );
        saved(
            &owner
                .submit(
                    "/admin/people/add",
                    USER_FORM,
                    "/admin/people/add",
                    &format!(
                        "{}&password={PASSWORD}&notify=1",
                        edit_fields("carol", &mail, true, &[moderator])
                    ),
                )
                .await,
        );
        let carol = account_on(&a, "carol").await.expect("carol was added to A");
        assert_eq!(carol.tenant_id, a.tenant);
        assert_eq!(roles_of(&a, carol.id).await, ["moderator"]);
        assert!(account_on(&b, "carol").await.is_none());
        // The mail is queued after the answer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_outbox WHERE tenant_id = $1")
            .bind(a.tenant)
            .fetch_one(&app().db)
            .await
            .unwrap()
            == 0
        {
            assert!(std::time::Instant::now() < deadline, "no welcome mail");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let (host, path) = mailed_link(&mail).await;
        assert_eq!(host.split(':').next().unwrap(), a.host);
        let set = Browser::anonymous(&a.host).page(&path).await;
        assert!(set.contains("user_password_reset"), "{set}");

        // Edit the username and the address.
        let edit = format!("/admin/people/{}/edit", carol.id);
        let new_mail = format!("caroline-{}@{BASE_DOMAIN}", a.machine);
        saved(
            &owner
                .submit(
                    &edit,
                    USER_FORM,
                    &edit,
                    &edit_fields("caroline", &new_mail, true, &[moderator]),
                )
                .await,
        );
        let caroline = account_on(&a, "caroline").await.expect("renamed");
        assert_eq!(
            (caroline.id, caroline.mail.as_str()),
            (carol.id, new_mail.as_str())
        );

        // Roles, given and taken.
        saved(&owner.save(&caroline, true, &[author], "").await);
        assert_eq!(roles_of(&a, carol.id).await, ["author"]);
        let changes: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_audit_log WHERE user_id = $1 AND actor_id = $2 \
             AND kind = 'user.roles_changed' AND details->>'role' IN ('author', 'moderator')",
        )
        .bind(carol.id)
        .bind(a.owner)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert!(changes >= 2, "role changes are recorded by name: {changes}");

        // Block and unblock.
        saved(&owner.save(&caroline, false, &[author], "").await);
        assert_eq!(account_on(&a, "caroline").await.unwrap().status, 0);
        saved(&owner.save(&caroline, true, &[author], "").await);
        assert_eq!(account_on(&a, "caroline").await.unwrap().status, 1);

        // A password reset, by mail.
        let sent = owner
            .submit(
                &edit,
                RESET_FORM,
                &format!("/admin/people/{}/password-reset", carol.id),
                "",
            )
            .await;
        saved(&sent);
        let (host, path) = mailed_link(&new_mail).await;
        assert_eq!(host.split(':').next().unwrap(), a.host);
        assert!(
            Browser::anonymous(&a.host)
                .page(&path)
                .await
                .contains("user_password_reset")
        );

        // Delete.
        let delete = format!("/admin/people/{}/delete", carol.id);
        saved(&owner.submit(&delete, DELETE_FORM, &delete, "").await);
        assert!(account_on(&a, "caroline").await.is_none());
        assert_eq!(account_on(&b, "alice").await.unwrap().id, alice_b.id);
    });
}

/// `html` without what differs on every answer: the id asked for and the
/// page's own CSRF token.
fn comparable(html: &str, id: Uuid) -> String {
    let html = html.replace(&id.to_string(), "ID");
    let marker = r#"name="csrf-token" content=""#;
    match html.split_once(marker) {
        Some((before, rest)) => {
            let after = rest.split_once('"').map_or("", |(_, after)| after);
            let token = &rest[..rest.len() - after.len()];
            format!(
                "{before}{}",
                after.replace(token.trim_end_matches('"'), "TOKEN")
            )
        }
        None => html,
    }
}

/// Every action on an account of B or of the network answers as one on an id
/// nobody has, and changes nothing.
#[test]
fn an_account_of_another_site_or_the_network_answers_like_no_account() {
    run_test(async {
        let a = seed_site("bg138c").await;
        let b = seed_site("bg138d").await;
        let alice = person(&a, "alice", &["author"]).await;
        let alice_b = person(&b, "alice", &["author"]).await;
        let network = network_account("bg138net", false).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        // Held in this server's account cache, as an account in use is.
        for user in [&alice_b, &network] {
            tenant_scope::scope(
                scope_of(user.tenant_id),
                app().state.users().find_by_id(user.id),
            )
            .await
            .unwrap()
            .expect("the account is there on its own host");
        }
        let before = (row(alice_b.id).await, row(network.id).await);
        let edit = format!("/admin/people/{}/edit", alice.id);
        let delete = format!("/admin/people/{}/delete", alice.id);
        let cancel = format!("/admin/people/{}/cancel", alice.id);
        let author = role_id(&a, "author").await;
        let values = edit_fields("mallory", "mallory@bg138-people.invalid", false, &[author]);

        // Locked, so her page has the unlock form.
        lock(&a.host, a.tenant, "alice").await;
        let nobody = Uuid::now_v7();
        for (action, page, form, fields) in [
            (
                "edit",
                &edit,
                USER_FORM,
                format!("{values}&password={NEW_PASSWORD}"),
            ),
            ("delete", &delete, DELETE_FORM, String::new()),
            ("cancel", &cancel, CANCEL_FORM, "method=delete".to_string()),
            ("password-reset", &edit, RESET_FORM, String::new()),
            ("unlock", &edit, UNLOCK_FORM, String::new()),
        ] {
            let mut answers = Vec::new();
            for id in [nobody, alice_b.id, network.id, b.owner, Uuid::nil()] {
                let path = format!("/admin/people/{id}/{action}");
                let html = owner.page(page).await;
                let posted = owner
                    .post(&path, format!("{}&{fields}", form_fields(&html, form)))
                    .await;
                let shown = owner.get(&path).await;
                answers.push((
                    id,
                    posted.status,
                    comparable(&posted.body, id),
                    shown.status,
                    comparable(&shown.body, id),
                ));
            }
            let (_, post_status, post_body, get_status, get_body) = answers[0].clone();
            assert_eq!(post_status, StatusCode::NOT_FOUND, "{action}: {post_body}");
            for (id, posted, body, shown, page) in &answers[1..] {
                assert_eq!(
                    (*posted, *shown),
                    (post_status, get_status),
                    "{action} {id}"
                );
                assert_eq!(body, &post_body, "{action} {id}");
                assert_eq!(page, &get_body, "{action} {id}");
            }
        }
        assert_eq!((row(alice_b.id).await, row(network.id).await), before);
        assert!(row(b.owner).await.is_some());
    });
}

/// An author and a moderator get 403 on every page and action, and nobody
/// without the permission sees a People link.
#[test]
fn people_is_offered_to_those_who_may_open_it_and_to_nobody_else() {
    run_test(async {
        let a = seed_site("bg138e").await;
        let alice = person(&a, "alice", &["author"]).await;
        person(&a, "mod", &["moderator"]).await;
        site_roles::add_role(
            &app().db,
            &a.machine,
            "desk",
            &["access administration pages", "administer comments"],
        )
        .await
        .unwrap();
        person(&a, "clerk", &["desk"]).await;

        for name in ["alice", "mod", "clerk"] {
            let browser = Browser::sign_in(&a.host, name).await;
            for path in [
                "/admin/people".to_string(),
                "/admin/people/add".to_string(),
                format!("/admin/people/{}/edit", alice.id),
                format!("/admin/people/{}/delete", alice.id),
            ] {
                assert_eq!(
                    browser.get(&path).await.status,
                    StatusCode::FORBIDDEN,
                    "{name} {path}"
                );
            }
            for action in ["edit", "delete", "unlock", "password-reset"] {
                let answer = browser
                    .post(
                        &format!("/admin/people/{}/{action}", alice.id),
                        String::new(),
                    )
                    .await;
                assert_eq!(answer.status, StatusCode::FORBIDDEN, "{name} {action}");
            }
            for path in ["/", "/admin", "/admin/search?q=users"] {
                let answer = browser.get(path).await;
                assert!(
                    !answer.body.contains("/admin/people"),
                    "{name} sees a People link on {path}"
                );
            }
        }

        let owner = Browser::sign_in(&a.host, "owner").await;
        // The sidebar and the card on the dashboard, and admin search.
        let dashboard = owner.page("/admin").await;
        assert!(dashboard.contains(r#"href="/admin/people""#), "{dashboard}");
        assert!(dashboard.contains("/admin/people/overview"));
        let found = owner.page("/admin/search?q=users").await;
        assert!(found.contains(r#"href="/admin/people""#), "{found}");
        // So are the pages about the site's roles and permissions; which
        // permission opens which page stays the network's.
        for path in ["/admin/people/roles", "/admin/people/permissions"] {
            assert_eq!(owner.get(path).await.status, StatusCode::OK, "{path}");
            assert!(dashboard.contains(&format!(r#"href="{path}""#)), "{path}");
        }
        let who_can = "/admin/people/who-can";
        assert_eq!(owner.get(who_can).await.status, StatusCode::FORBIDDEN);
        assert!(!dashboard.contains(&format!(r#"href="{who_can}""#)));
    });
}

/// Add a `deputy` role to `site`: it lists what an owner's and an author's
/// role do, `administer site members` among them, and is not an owner.
async fn deputy_role(site: &Site) {
    site_roles::add_role(
        &app().db,
        &site.machine,
        "deputy",
        site_roles::OWNER_PERMISSIONS,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT d.id, p.permission FROM roles d \
         JOIN roles r ON r.tenant_id = d.tenant_id AND r.machine_name = 'author' \
         JOIN role_permissions p ON p.role_id = r.id \
         WHERE d.tenant_id = $1 AND d.machine_name = 'deputy' ON CONFLICT DO NOTHING",
    )
    .bind(site.tenant)
    .execute(&app().db)
    .await
    .unwrap();
}

/// The last active owner cannot be blocked, deleted or demoted, by any of the
/// ways there are; with two owners, one can be.
#[test]
fn a_site_keeps_at_least_one_active_owner() {
    run_test(async {
        let a = seed_site("bg138f").await;
        // Someone else who may change an owner's account without being one, so
        // the owner is not acting on their own and the last owner is still the
        // last: a role with the every permission setting, which no screen of a
        // site gives.
        deputy_role(&a).await;
        sqlx::query(
            "UPDATE roles SET is_admin = TRUE WHERE tenant_id = $1 AND machine_name = 'deputy'",
        )
        .bind(a.tenant)
        .execute(&app().db)
        .await
        .unwrap();
        person(&a, "deputy", &["deputy"]).await;
        // A second owner who is blocked does not count.
        let spare = person(&a, "spare", &["owner"]).await;
        let deputy = Browser::sign_in(&a.host, "deputy").await;
        let owner_role = role_id(&a, "owner").await;
        saved(&deputy.save(&spare, false, &[owner_role], "").await);

        let owner = account_on(&a, "owner").await.unwrap();
        let owner_browser = Browser::sign_in(&a.host, "owner").await;
        let before = row(owner.id).await;
        let delete = format!("/admin/people/{}/delete", owner.id);
        let cancel = format!("/admin/people/{}/cancel", owner.id);
        for (what, answer) in [
            ("block", deputy.save(&owner, false, &[owner_role], "").await),
            ("demote", deputy.save(&owner, true, &[], "").await),
            (
                "demote themselves",
                owner_browser.save(&owner, true, &[], "").await,
            ),
            (
                "delete",
                deputy.submit(&delete, DELETE_FORM, &delete, "").await,
            ),
            (
                "cancel by blocking",
                deputy
                    .submit(&cancel, CANCEL_FORM, &cancel, "method=block")
                    .await,
            ),
            (
                "cancel by deleting",
                deputy
                    .submit(&cancel, CANCEL_FORM, &cancel, "method=reassign")
                    .await,
            ),
        ] {
            assert_eq!(
                answer.status,
                StatusCode::FORBIDDEN,
                "{what}: {}",
                answer.body
            );
            assert!(
                answer.body.contains("owner"),
                "{what} says why: {}",
                answer.body
            );
            assert_eq!(row(owner.id).await, before, "{what} changed the owner");
        }
        // Nothing half done: the refused deletion ended no session.
        assert_eq!(
            owner_browser.get("/admin/people").await.status,
            StatusCode::OK
        );

        // With two active owners, one can be blocked, and one can be demoted.
        saved(&deputy.save(&spare, true, &[owner_role], "").await);
        saved(&deputy.save(&owner, false, &[owner_role], "").await);
        saved(&deputy.save(&owner, true, &[owner_role], "").await);
        saved(&deputy.save(&owner, true, &[], "").await);
        assert_eq!(roles_of(&a, owner.id).await, Vec::<String>::new());
        saved(&deputy.save(&owner, true, &[owner_role], "").await);
        let delete = format!("/admin/people/{}/delete", spare.id);
        saved(&deputy.submit(&delete, DELETE_FORM, &delete, "").await);
    });
}

/// Someone who manages a site's people and is not an owner cannot give a role
/// that holds a permission they lack or act on an account that holds one.
/// They cannot give an implicit role or the system role, or change a service
/// account, whatever they post, and nor can an owner.
#[test]
fn an_owner_acts_within_the_permissions_they_hold() {
    run_test(async {
        let a = seed_site("bg138g").await;
        let b = seed_site("bg138h").await;
        deputy_role(&a).await;
        person(&a, "deputy", &["deputy"]).await;
        // A permission a site role may hold, and the deputy's does not.
        site_roles::add_role(&app().db, &a.machine, "keeper", &["set item retention"])
            .await
            .unwrap();
        let alice = person(&a, "alice", &["author"]).await;
        let kept = person(&a, "kept", &["keeper"]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let deputy = Browser::sign_in(&a.host, "deputy").await;
        let author = role_id(&a, "author").await;

        let keeper = role_id(&a, "keeper").await;
        let mut forged = vec![author, keeper, role_id(&b, "moderator").await];
        for name in ["anonymous", "authenticated", "system"] {
            forged.push(role_id(&a, name).await);
        }
        forged.push(trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID);
        deputy.save(&alice, true, &forged, "").await;
        assert_eq!(roles_of(&a, alice.id).await, ["author"]);
        // An owner holds everything here, so of these only the roles that are
        // nobody's to give, and the other site's, are left out.
        forged.retain(|id| *id != keeper);
        owner.save(&alice, true, &forged, "").await;
        assert_eq!(roles_of(&a, alice.id).await, ["author"]);

        let edit = format!("/admin/people/{}/edit", kept.id);
        assert_eq!(deputy.get(&edit).await.status, StatusCode::FORBIDDEN);
        let own = format!("/admin/people/{}/edit", alice.id);
        let before = row(kept.id).await;
        let answer = deputy
            .submit(&own, USER_FORM, &edit, &edit_fields("kept", "", false, &[]))
            .await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        assert_eq!(row(kept.id).await, before);

        for kind in ["system", "deleted"] {
            let service: Uuid = sqlx::query_scalar(
                "SELECT id FROM users WHERE tenant_id = $1 AND service_kind = $2",
            )
            .bind(a.tenant)
            .bind(kind)
            .fetch_one(&app().db)
            .await
            .unwrap();
            let before = row(service).await;
            for browser in [&owner, &deputy] {
                let answer = browser
                    .submit(
                        &own,
                        USER_FORM,
                        &format!("/admin/people/{service}/edit"),
                        &format!(
                            "{}&password={PASSWORD}",
                            edit_fields("mine", "", true, &[author])
                        ),
                    )
                    .await;
                assert_ne!(answer.status, StatusCode::SEE_OTHER, "{kind}");
                assert_eq!(row(service).await, before, "{kind}");
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 2. The sign in lock
// ---------------------------------------------------------------------------

/// Five wrong passwords lock `alice` on A; the list and her page say so and
/// until when; after Unlock the right password works from the same address, at
/// once. B's `alice` stays locked. The unlock is recorded.
#[test]
fn an_owner_unlocks_an_account_from_the_list_and_from_its_page() {
    run_test(async {
        let a = seed_site("bg138i").await;
        let b = seed_site("bg138j").await;
        let alice = person(&a, "alice", &["author"]).await;
        person(&b, "alice", &["author"]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let edit = format!("/admin/people/{}/edit", alice.id);
        let unlock = format!("/admin/people/{}/unlock", alice.id);
        for page in ["/admin/people", edit.as_str()] {
            let html = owner.page(page).await;
            assert!(!html.contains("Sign in is locked"), "{page}");
            assert!(!html.contains(&unlock), "{page}");
        }

        let on_b = lock(&b.host, b.tenant, "alice").await;
        let list = owner.page("/admin/people").await;
        assert!(!list.contains("Sign in is locked"), "B's lock shows on A");

        for (page, typed) in [
            ("/admin/people", "alice"),
            (edit.as_str(), alice.mail.as_str()),
        ] {
            let there = lock(&a.host, a.tenant, typed).await;
            let html = owner.page(page).await;
            assert!(html.contains("Sign in is locked until"), "{page}: {html}");
            let until = html.split("Sign in is locked until ").nth(1).unwrap();
            assert!(
                until[..60.min(until.len())].contains(':'),
                "{page} says until when"
            );
            assert!(!html.contains(&there.ip), "{page} shows no address");

            // Without the token nothing is cleared.
            let refused = owner.post(&unlock, String::new()).await;
            assert_ne!(refused.status, StatusCode::SEE_OTHER);
            assert!(locked(a.tenant, typed, &there).await);

            saved(&owner.submit(page, UNLOCK_FORM, &unlock, "").await);
            let (status, _) = there.try_sign_in(typed, PASSWORD).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "signs in as {typed} after Unlock on {page}"
            );
        }
        assert!(
            locked(b.tenant, "alice", &on_b).await,
            "B's alice stays locked"
        );

        let recorded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_audit_log \
             WHERE user_id = $1 AND actor_id = $2 AND kind = 'user.unlocked'",
        )
        .bind(alice.id)
        .bind(a.owner)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(recorded, 2);
    });
}

/// `trovato user unlock` clears both forms of the lock on the site named and
/// says whether there was one.
#[test]
fn the_command_line_unlocks_an_account_of_a_site() {
    run_test(async {
        let a = seed_site("bg138k").await;
        let b = seed_site("bg138l").await;
        let alice = person(&a, "alice", &[]).await;
        person(&b, "alice", &[]).await;
        let by_name = lock(&a.host, a.tenant, "alice").await;
        let by_mail = lock(&a.host, a.tenant, &alice.mail.to_uppercase()).await;
        let on_b = lock(&b.host, b.tenant, "alice").await;

        let (code, out) = cli(&["user", "unlock", "alice", "--site", &a.machine]).await;
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("Unlocked"), "{out}");
        for (browser, typed) in [(&by_name, "alice"), (&by_mail, alice.mail.as_str())] {
            let (status, _) = browser.try_sign_in(typed, PASSWORD).await;
            assert_eq!(status, StatusCode::OK, "signs in as {typed}");
        }
        assert!(locked(b.tenant, "alice", &on_b).await);

        let (code, out) = cli(&["user", "unlock", "alice", "--site", &a.machine]).await;
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("not locked"), "{out}");
        let (code, out) = cli(&["user", "unlock", "nobody", "--site", &a.machine]).await;
        assert_ne!(code, Some(0), "{out}");
    });
}

/// Setting a new password clears the lock: by the reset link, on the admin
/// form and with `trovato user reset-password`.
#[test]
fn setting_a_password_clears_the_lock() {
    run_test(async {
        let a = seed_site("bg138m").await;
        let b = seed_site("bg138n").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let on_b = {
            person(&b, "linked", &[]).await;
            lock(&b.host, b.tenant, "linked").await
        };

        // The reset link.
        let linked = person(&a, "linked", &[]).await;
        let by_name = lock(&a.host, a.tenant, "linked").await;
        let by_mail = lock(&a.host, a.tenant, &linked.mail).await;
        let (_, token) = trovato_kernel::models::PasswordResetToken::create(&app().db, linked.id)
            .await
            .unwrap();
        let page = format!("/user/password-reset/{token}");
        let mut visitor = Browser::anonymous(&a.host);
        let opened = app()
            .request(
                Request::get(&page)
                    .header(header::HOST, &a.host)
                    .header("x-forwarded-for", &visitor.ip)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        visitor.cookies = extract_cookies(&opened);
        saved(
            &visitor
                .submit(
                    &page,
                    "user_password_reset",
                    &page,
                    &format!("password={NEW_PASSWORD}&confirm_password={NEW_PASSWORD}"),
                )
                .await,
        );
        for (browser, typed) in [(&by_name, "linked"), (&by_mail, linked.mail.as_str())] {
            let (status, _) = browser.try_sign_in(typed, NEW_PASSWORD).await;
            assert_eq!(status, StatusCode::OK, "{typed} after the reset link");
        }

        // The admin form.
        let edited = person(&a, "edited", &[]).await;
        let there = lock(&a.host, a.tenant, "edited").await;
        saved(
            &owner
                .save(&edited, true, &[], &format!("&password={NEW_PASSWORD}"))
                .await,
        );
        let (status, _) = there.try_sign_in("edited", NEW_PASSWORD).await;
        assert_eq!(status, StatusCode::OK, "after the admin form");

        // The command line.
        person(&a, "typed", &[]).await;
        let there = lock(&a.host, a.tenant, "typed").await;
        let (code, out) = cli(&[
            "user",
            "reset-password",
            "typed",
            NEW_PASSWORD,
            "--site",
            &a.machine,
        ])
        .await;
        assert_eq!(code, Some(0), "{out}");
        let (status, _) = there.try_sign_in("typed", NEW_PASSWORD).await;
        assert_eq!(status, StatusCode::OK, "after reset-password: {out}");

        assert!(locked(b.tenant, "linked", &on_b).await, "B's stays locked");
    });
}

// ---------------------------------------------------------------------------
// 3. The network host
// ---------------------------------------------------------------------------

/// On the network host a network administrator unlocks a network account;
/// a visitor and an ordinary account cannot. A site's account is not there.
#[test]
fn a_network_administrator_unlocks_a_network_account() {
    run_test(async {
        let a = seed_site("bg138o").await;
        let admin = network_account("bg138admin", true).await;
        let plain = network_account("bg138plain", false).await;
        let target = network_account("bg138locked", false).await;
        let there = lock(NETWORK_HOST, DEFAULT_TENANT_ID, &target.name).await;
        let unlock = format!("/admin/people/{}/unlock", target.id);

        let visitor = Browser::anonymous(NETWORK_HOST);
        let ordinary = Browser::sign_in(NETWORK_HOST, &plain.name).await;
        assert_eq!(
            visitor.post(&unlock, String::new()).await.status,
            StatusCode::FORBIDDEN,
            "a visitor is asked to sign in"
        );
        assert_eq!(
            ordinary.post(&unlock, String::new()).await.status,
            StatusCode::FORBIDDEN
        );
        assert!(locked(DEFAULT_TENANT_ID, &target.name, &there).await);

        let browser = Browser::sign_in(NETWORK_HOST, &admin.name).await;
        let edit = format!("/admin/people/{}/edit", target.id);
        let html = browser.page(&edit).await;
        assert!(html.contains("Sign in is locked until"));
        saved(&browser.submit(&edit, UNLOCK_FORM, &unlock, "").await);
        let (status, _) = there.try_sign_in(&target.name, PASSWORD).await;
        assert_eq!(status, StatusCode::OK);

        assert_eq!(
            browser
                .get(&format!("/admin/people/{}/edit", a.owner))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    });
}
