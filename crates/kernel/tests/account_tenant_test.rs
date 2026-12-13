#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every account belongs to one tenant (BG56).
//!
//! In `host` mode an account belongs to one blog, or to the network. It signs
//! in on its own host only, its name and address are unique within the tenant,
//! `trovato import --blog` loads a blog's accounts with its content, and the
//! database refuses a network role on a blog account, a blog role or an
//! authored item across tenants. A single site install is unchanged.
//!
//! The migration is held by `account_tenant_migration_test.rs`.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app, once for every
//! test here, and removes every blog and account it makes.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::import::{ImportReport, import_with};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::User;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::services::{blog_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg56-accounts.invalid";
const BASE_DOMAIN: &str = "bg56-accounts.invalid";
const PASSWORD: &str = "test-password-123";
const Y2014: i64 = 1_388_534_400;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                TestApp::with_config(|config| {
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

/// A blog with its own domain, owned by a new account `owner` (`mail`).
struct Blog {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

async fn wait_for_route(app: &TestApp, hostname: &str, tenant: Uuid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A blog made through the production service, removed with its accounts and
/// rows when the test ends.
async fn seed_blog(app: &TestApp, label: &str, owner: &str, mail: &str) -> Blog {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine = format!("{label}-{suffix}");
    let created = tenant_service::create_blog_with_new_owner(
        &app.db,
        label,
        &machine,
        owner,
        mail,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create blog");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM comment WHERE tenant_id = $1",
            "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let host = created.primary_domain.expect("a primary domain");
    wait_for_route(app, &host, tenant).await;
    Blog {
        host,
        tenant,
        machine,
        owner: created.owner_id,
    }
}

/// Give the blog's account `name` the password [`PASSWORD`].
async fn set_password(app: &TestApp, blog: &Blog, name: &str) {
    let user = tenant_scope::scope(scope_of(blog.tenant), User::find_by_name(&app.db, name))
        .await
        .expect("look up the account")
        .expect("the account exists");
    User::update_password(&app.db, user.id, PASSWORD)
        .await
        .expect("set the password");
}

/// A network account removed when the test ends.
async fn network_account(app: &TestApp, tag: &str, admin: bool) -> User {
    let name = common::username(tag);
    if admin {
        app.create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
    } else {
        app.create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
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

/// Sign `name` in on `host`: the cookies, or the refusing status.
async fn login(app: &TestApp, host: &str, name: &str) -> Result<String, StatusCode> {
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(&format!("{host}{name}"));
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    if response.status() == StatusCode::OK {
        Ok(extract_cookies(&response))
    } else {
        Err(response.status())
    }
}

/// Whether `cookies` are a signed in session on `host`: the account page
/// answers it, and sends anyone else to sign in.
async fn signed_in_on(app: &TestApp, host: &str, cookies: &str) -> bool {
    let response = app
        .request_with_cookies(
            Request::get("/user/profile")
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    response.status() == StatusCode::OK
}

async fn import_for(
    app: &TestApp,
    tenant: Uuid,
    lines: &[serde_json::Value],
) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    tenant_scope::scope(
        scope_of(tenant),
        import_with(&app.state, text.as_bytes(), false, Default::default()),
    )
    .await
}

fn user_line(id: Uuid, name: &str, mail: &str) -> serde_json::Value {
    json!({ "type": "user", "id": id, "name": name, "mail": mail, "created": Y2014 })
}

/// Two blogs each have an `alice` with one address: two accounts. Each signs
/// in on her own host only, and her session on the other blog's host and on
/// the network host is a signed out one.
#[test]
fn the_same_name_and_address_are_two_accounts_that_sign_in_on_their_own_host() {
    run_test(async {
        let app = host_app();
        let mail = format!(
            "alice-{}@{BASE_DOMAIN}",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        let one = seed_blog(app, "bg56a", "alice", &mail).await;
        let two = seed_blog(app, "bg56b", "alice", &mail).await;
        assert_ne!(one.owner, two.owner);
        set_password(app, &one, "alice").await;
        set_password(app, &two, "alice").await;

        let on_one = login(app, &one.host, "alice")
            .await
            .expect("sign in on one");
        let on_two = login(app, &two.host, "alice")
            .await
            .expect("sign in on two");
        assert!(signed_in_on(app, &one.host, &on_one).await);
        assert!(signed_in_on(app, &two.host, &on_two).await);

        assert!(
            !signed_in_on(app, &two.host, &on_one).await,
            "blog one's session is signed out on blog two"
        );
        assert!(
            !signed_in_on(app, NETWORK_HOST, &on_one).await,
            "blog one's session is signed out on the network host"
        );
        assert!(!signed_in_on(app, &one.host, &on_two).await);

        // No network account of that name: she cannot sign in there.
        assert!(login(app, NETWORK_HOST, "alice").await.is_err());
    });
}

/// Lookups by name, address and id read the scope's accounts only, and the
/// plugin host's account reads too.
#[test]
fn lookups_read_only_the_scopes_accounts() {
    run_test(async {
        let app = host_app();
        let mail = format!(
            "bob-{}@{BASE_DOMAIN}",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        let one = seed_blog(app, "bg56c", "bob", &mail).await;
        let two = seed_blog(app, "bg56d", "bob", &mail).await;

        for (blog, other) in [(&one, &two), (&two, &one)] {
            tenant_scope::scope(scope_of(blog.tenant), async {
                let by_name = User::find_by_name(&app.db, "BOB").await.unwrap().unwrap();
                assert_eq!(by_name.id, blog.owner);
                let by_mail = User::find_by_mail(&app.db, &mail.to_uppercase())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(by_mail.id, blog.owner);
                assert!(
                    User::find_by_id(&app.db, other.owner)
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    app.state
                        .users()
                        .find_by_id(other.owner)
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    app.state
                        .users()
                        .find_by_id(blog.owner)
                        .await
                        .unwrap()
                        .is_some()
                );
                // The anonymous account is every tenant's.
                assert!(
                    User::find_by_id(&app.db, Uuid::nil())
                        .await
                        .unwrap()
                        .is_some()
                );

                // What a plugin's account reads answer here.
                let ids = json!([other.owner.to_string(), blog.owner.to_string()]).to_string();
                let loaded = trovato_kernel::host::user::load_users_json(&app.db, &ids)
                    .await
                    .unwrap();
                let loaded: Vec<serde_json::Value> = serde_json::from_str(&loaded).unwrap();
                assert_eq!(loaded.len(), 1, "another blog's account is not found");
                assert_eq!(loaded[0]["id"], json!(blog.owner.to_string()));
                let named = trovato_kernel::host::user::find_user_by_name_json(&app.db, "bob")
                    .await
                    .unwrap();
                assert!(named.contains(&blog.owner.to_string()), "{named}");
            })
            .await;
        }
        // The network host sees neither.
        tenant_scope::scope(scope_of(DEFAULT_TENANT_ID), async {
            assert!(
                User::find_by_name(&app.db, "bob")
                    .await
                    .unwrap()
                    .is_none_or(|u| u.id != one.owner && u.id != two.owner)
            );
            assert!(
                User::find_by_id(&app.db, one.owner)
                    .await
                    .unwrap()
                    .is_none()
            );
        })
        .await;
    });
}

/// `trovato blog member add one bob` finds blog one's `bob` only.
#[test]
fn member_add_finds_the_blogs_own_accounts_only() {
    run_test(async {
        let app = host_app();
        let one = seed_blog(app, "bg56e", "ownerone", "").await;
        let two = seed_blog(app, "bg56f", "ownertwo", "").await;
        // `bob` exists on blog two only.
        tenant_scope::scope(scope_of(two.tenant), async {
            trovato_kernel::models::User::create(
                &app.db,
                trovato_kernel::models::CreateUser {
                    name: "bob".into(),
                    password: String::new(),
                    mail: String::new(),
                    is_admin: false,
                    display_name: String::new(),
                },
            )
            .await
            .unwrap()
        })
        .await;
        blog_roles::add_member(&app.db, &one.machine, "bob", &["author"])
            .await
            .expect("an unknown name is the same answer as a known one");
        let members = blog_roles::list_members(&app.db, one.tenant).await.unwrap();
        assert!(
            members.iter().all(|m| m.name != "bob"),
            "blog two's bob is not blog one's member"
        );
        // And a blog's own account is found.
        tenant_scope::scope(scope_of(one.tenant), async {
            trovato_kernel::models::User::create(
                &app.db,
                trovato_kernel::models::CreateUser {
                    name: "bob".into(),
                    password: String::new(),
                    mail: String::new(),
                    is_admin: false,
                    display_name: String::new(),
                },
            )
            .await
            .unwrap()
        })
        .await;
        blog_roles::add_member(&app.db, &one.machine, "bob", &["author"])
            .await
            .unwrap();
        let members = blog_roles::list_members(&app.db, one.tenant).await.unwrap();
        assert!(members.iter().any(|m| m.name == "bob"));
    });
}

/// `trovato import --blog one`: users, an item and a comment authored by them
/// in one run; a rerun changes nothing; an id another blog holds fails naming
/// it, and nothing lands on the default tenant or on blog two.
#[test]
fn import_loads_a_blogs_accounts_with_its_content() {
    run_test(async {
        let app = host_app();
        let one = seed_blog(app, "bg56g", "ownerone", "").await;
        let two = seed_blog(app, "bg56h", "ownertwo", "").await;

        let (carol, dave, item, comment) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        let file = vec![
            user_line(carol, "carol", "carol@bg56-import.invalid"),
            user_line(dave, "dave", ""),
            json!({
                "type": "item", "id": item, "item_type": "page", "title": "By carol",
                "author_id": carol, "created": Y2014, "changed": Y2014,
                "fields": {"body": {"value": "<p>x</p>", "format": "filtered_html"}}
            }),
            json!({
                "type": "comment", "id": comment, "item_id": item, "parent_id": null,
                "author_id": dave, "subject": "Re", "body": "<p>y</p>",
                "created": Y2014, "changed": Y2014
            }),
        ];
        let report = import_for(app, one.tenant, &file)
            .await
            .expect("import for one");
        assert_eq!(report.of("user").created, 2);
        assert_eq!(report.of("item").created, 1);
        assert_eq!(report.of("comment").created, 1);

        for (sql, id) in [
            ("SELECT tenant_id FROM users WHERE id = $1", carol),
            ("SELECT tenant_id FROM users WHERE id = $1", dave),
            ("SELECT tenant_id FROM item WHERE id = $1", item),
            ("SELECT tenant_id FROM comment WHERE id = $1", comment),
        ] {
            let tenant: Uuid = sqlx::query_scalar(sql)
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(tenant, one.tenant, "{sql} {id}");
        }
        let members: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_tenant WHERE tenant_id = $1 AND user_id = ANY($2)",
        )
        .bind(one.tenant)
        .bind(vec![carol, dave])
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(members, 2, "an account of a blog is a member of it");

        let again = import_for(app, one.tenant, &file).await.expect("rerun");
        assert_eq!(again.changes(), 0, "a rerun is no changes");

        let strays: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = ANY($1) AND tenant_id <> $2")
                .bind(vec![carol, dave])
                .bind(one.tenant)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(strays, 0, "no account landed on the network or on blog two");

        // Blog two holds `carol`'s id: the run for blog two refuses it...
        let refused = import_for(app, two.tenant, &[user_line(carol, "carol", "")]).await;
        let message = format!("{:#}", refused.expect_err("another blog's id is refused"));
        assert!(
            message.contains(&one.machine),
            "names the holder: {message}"
        );
        // ...and so does a delete of it.
        let delete = json!({ "type": "delete", "kind": "user", "id": carol });
        let refused = import_for(app, two.tenant, &[delete]).await;
        assert!(
            refused.is_err(),
            "a delete of another blog's account is refused"
        );

        // A user record on the network host's run is the network's own.
        let network = Uuid::now_v7();
        let name = common::username("bg56net");
        import_for(app, DEFAULT_TENANT_ID, &[user_line(network, &name, "")])
            .await
            .expect("import for the network");
        let (db, id) = (app.db.clone(), network);
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        let tenant: Uuid = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
            .bind(network)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(tenant, DEFAULT_TENANT_ID);
    });
}

/// The database refuses what the triggers name: an item or comment authored
/// by another tenant's account (from the model and from raw SQL), a network
/// role on a blog account, and a blog role or membership on another tenant's
/// account. The anonymous account stays allowed.
#[test]
fn the_database_refuses_an_account_across_tenants() {
    run_test(async {
        let app = host_app();
        let one = seed_blog(app, "bg56i", "ownerone", "").await;
        let two = seed_blog(app, "bg56j", "ownertwo", "").await;

        // An item on blog one by blog two's account: raw SQL.
        let raw = sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id) \
             VALUES ($1, 'page', 'x', $2, 1, 0, 0, $3)",
        )
        .bind(Uuid::now_v7())
        .bind(two.owner)
        .bind(one.tenant)
        .execute(&app.db)
        .await;
        assert!(raw.is_err(), "raw SQL: {raw:?}");

        // The same through the model.
        let model = tenant_scope::scope(
            scope_of(one.tenant),
            app.state.items().create(
                trovato_kernel::models::CreateItem {
                    item_type: "page".to_string(),
                    title: "x".to_string(),
                    author_id: two.owner,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &trovato_kernel::tap::UserContext::administrator(
                    Uuid::nil(),
                    vec!["administer site".to_string()],
                ),
            ),
        )
        .await;
        assert!(model.is_err(), "the model refuses it too");

        // The anonymous author is every tenant's, and the blog's own is fine.
        for author in [Uuid::nil(), one.owner] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id) \
                 VALUES ($1, 'page', 'ok', $2, 1, 0, 0, $3)",
            )
            .bind(id)
            .bind(author)
            .bind(one.tenant)
            .execute(&app.db)
            .await
            .expect("an allowed author");
        }

        // A network role on a blog account.
        let role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id IS NULL LIMIT 1")
            .fetch_one(&app.db)
            .await
            .unwrap();
        let assigned = sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
            .bind(one.owner)
            .bind(role)
            .execute(&app.db)
            .await;
        assert!(assigned.is_err(), "a blog account holds no network role");

        // A blog role on a network account, and a membership of another tenant.
        let net = network_account(app, "bg56net", false).await;
        let blog_role: Uuid =
            sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 LIMIT 1")
                .bind(one.tenant)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let member = sqlx::query("INSERT INTO user_tenant (user_id, tenant_id) VALUES ($1, $2)")
            .bind(net.id)
            .bind(one.tenant)
            .execute(&app.db)
            .await;
        assert!(member.is_err(), "a network account is no member of a blog");
        let assigned = sqlx::query(
            "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3)",
        )
        .bind(net.id)
        .bind(one.tenant)
        .bind(blog_role)
        .execute(&app.db)
        .await;
        assert!(assigned.is_err(), "a blog role on a network account");
        let member = sqlx::query("INSERT INTO user_tenant (user_id, tenant_id) VALUES ($1, $2)")
            .bind(two.owner)
            .bind(one.tenant)
            .execute(&app.db)
            .await;
        assert!(member.is_err(), "another blog's account is no member");
    });
}

/// `trovato blog create three --owner carol --owner-mail ...` makes `carol`
/// on blog three, with no password; `reset-password --blog three` sets one,
/// and she signs in on three only.
#[test]
fn a_blog_is_created_with_its_owner_on_it() {
    run_test(async {
        let app = host_app();
        let three = seed_blog(app, "bg56k", "carol", "carol@bg56-three.invalid").await;
        let carol =
            tenant_scope::scope(scope_of(three.tenant), User::find_by_name(&app.db, "carol"))
                .await
                .unwrap()
                .expect("carol is an account of the blog");
        assert_eq!(carol.tenant_id, three.tenant);
        assert_eq!(carol.mail, "carol@bg56-three.invalid");
        assert!(carol.pass.is_empty(), "no password is set");
        assert!(login(app, &three.host, "carol").await.is_err());
        let owners = blog_roles::list_members(&app.db, three.tenant)
            .await
            .unwrap();
        assert!(
            owners
                .iter()
                .any(|m| m.name == "carol" && m.roles == vec!["owner".to_string()])
        );

        // What `user reset-password --blog three carol` does.
        set_password(app, &three, "carol").await;
        let cookies = login(app, &three.host, "carol")
            .await
            .expect("signs in on three");
        assert!(signed_in_on(app, &three.host, &cookies).await);
        assert!(!signed_in_on(app, NETWORK_HOST, &cookies).await);
    });
}

/// An operator on the network host is not signed in on a blog's host, and a
/// blog account is not on the network's.
#[test]
fn operators_stay_on_the_network() {
    run_test(async {
        let app = host_app();
        let one = seed_blog(app, "bg56l", "ownerone", "").await;
        let admin = network_account(app, "bg56adm", true).await;
        let cookies = login(app, NETWORK_HOST, &admin.name)
            .await
            .expect("network sign in");
        assert!(signed_in_on(app, NETWORK_HOST, &cookies).await);
        assert!(
            !signed_in_on(app, &one.host, &cookies).await,
            "signed out on a blog"
        );
        assert!(login(app, &one.host, &admin.name).await.is_err());
    });
}

/// A reset or verification token names an account of one tenant and is good
/// on that tenant's host only: on another blog's host, or the network's, it
/// is not found and stays unspent.
#[test]
fn a_token_is_redeemed_on_its_own_tenants_host_only() {
    run_test(async {
        use trovato_kernel::models::email_verification::PURPOSE_REGISTRATION;
        use trovato_kernel::models::{EmailVerificationToken, PasswordResetToken};
        let app = host_app();
        let one = seed_blog(app, "bg56t", "tokenone", "").await;
        let two = seed_blog(app, "bg56u", "tokentwo", "").await;

        let (_, reset) = PasswordResetToken::create(&app.db, one.owner)
            .await
            .expect("reset token");
        let (_, verify) = EmailVerificationToken::create(&app.db, one.owner, PURPOSE_REGISTRATION)
            .await
            .expect("verification token");

        for other in [two.tenant, DEFAULT_TENANT_ID] {
            let in_other = tenant_scope::scope(scope_of(other), async {
                (
                    PasswordResetToken::find_valid(&app.db, &reset)
                        .await
                        .unwrap(),
                    PasswordResetToken::consume(&app.db, &reset).await.unwrap(),
                    EmailVerificationToken::find_valid(&app.db, &verify, PURPOSE_REGISTRATION)
                        .await
                        .unwrap(),
                )
            })
            .await;
            assert!(in_other.0.is_none() && in_other.1.is_none() && in_other.2.is_none());
        }

        tenant_scope::scope(scope_of(one.tenant), async {
            assert!(
                EmailVerificationToken::find_valid(&app.db, &verify, PURPOSE_REGISTRATION)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                PasswordResetToken::consume(&app.db, &reset).await.unwrap(),
                Some(one.owner),
                "the token was left unspent by the other hosts"
            );
        })
        .await;
    });
}
