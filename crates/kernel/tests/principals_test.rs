#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Explicit principals (BG95): who is acting is the anonymous visitor, a
//! person, or the `system` service account, and never an id that is compared
//! against a sentinel.
//!
//! - An anonymous visitor is never the author of anything, imported items
//!   included.
//! - Background work holds only what the `system` role grants.
//! - A command run `--as` a user holds that user's access and no more.
//! - A deleted account's content belongs to the `deleted user` account.
//! - The migration leaves no row authored by the nil id.
//! - On a site's host a network `system` account grants nothing.
//!
//! Requires Postgres + Redis (the shared `TestApp`). Every row a test creates is
//! removed by a cleanup registered where it is created.

mod common;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::group::{GroupContentType, GroupRole, GroupType, GroupVisibility, RoleScope};
use trovato_kernel::models::user::{ServiceKind, User};
use trovato_kernel::models::{CreateItem, Item};
use trovato_kernel::tap::{Actor, UserContext};
use uuid::Uuid;

const MIGRATION: &str = include_str!("../migrations/20261231003201_principals.sql");

/// An item of the conference type authored by `author`, removed when the test
/// ends. `status` 0 is unpublished.
async fn item_by(app: &TestApp, author: Uuid, status: i16, title: &str) -> Item {
    app.ensure_conference_type().await;
    let admin = UserContext::administrator(Uuid::now_v7(), Vec::new());
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(status),
                promote: None,
                sticky: None,
                fields: Some(serde_json::json!({
                    "field_start_date": "2026-05-01",
                    "field_end_date": "2026-05-02"
                })),
                stage_id: None,
                language: Some("en".to_string()),
                log: None,
            },
            &admin,
        )
        .await
        .expect("create the item");
    let pool = app.db.clone();
    let id = item.id;
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    item
}

/// The network's service account of `kind`.
async fn service(app: &TestApp, kind: ServiceKind) -> Uuid {
    let mut conn = app.db.acquire().await.unwrap();
    User::service_account_id(
        &mut conn,
        trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        kind,
    )
    .await
    .expect("the service account")
}

/// A person, removed with what they own when the test ends.
async fn person(app: &TestApp, label: &str) -> Uuid {
    let name = common::username(label);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM comment WHERE author_id = $1",
            "DELETE FROM item WHERE author_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

/// A site, removed with its accounts when the test ends.
async fn site(app: &TestApp, label: &str) -> Uuid {
    let machine = format!(
        "bg95-{label}-{}",
        &Uuid::now_v7().simple().to_string()[20..]
    );
    let tenant = trovato_kernel::models::tenant::Tenant::create(&app.db, &machine, &machine)
        .await
        .expect("create a site")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&pool).await;
        }
    });
    tenant
}

fn own_grants(ctx: &mut UserContext) {
    ctx.permissions = [
        "access content",
        "view own unpublished content",
        "edit own content",
        "edit own conference",
        "delete own content",
        "delete own conference",
    ]
    .map(String::from)
    .to_vec();
}

#[test]
fn an_anonymous_visitor_is_never_the_author_of_anything() {
    run_test(async {
        let app = shared_app().await;
        let system = service(app, ServiceKind::System).await;
        let deleted = service(app, ServiceKind::Deleted).await;
        // What config import writes: an item authored by an account the
        // anonymous visitor is not.
        let imported = item_by(app, system, 0, "bg95 imported").await;
        let kept = item_by(app, deleted, 0, "bg95 kept").await;

        let mut visitor = UserContext::anonymous();
        own_grants(&mut visitor);
        assert_eq!(visitor.actor(), Actor::Anonymous);
        for item in [&imported, &kept] {
            assert!(!visitor.is_author(item.author_id));
            for op in ["view", "edit", "delete"] {
                assert!(
                    !app.state
                        .items()
                        .check_access(item, op, &visitor)
                        .await
                        .unwrap(),
                    "the visitor must not hold {op} on an item with no author of their own"
                );
            }
        }

        // The control: a signed in author with the same grants holds them.
        let author = person(app, "bg95author").await;
        let own = item_by(app, author, 0, "bg95 own").await;
        let mut me = UserContext::authenticated(author, Vec::new());
        own_grants(&mut me);
        assert!(me.is_author(own.author_id));
        assert!(
            app.state
                .items()
                .check_access(&own, "edit", &me)
                .await
                .unwrap()
        );

        // Nor is the system principal ever an author, whatever it holds.
        let mut bg = UserContext::system(system, Vec::new());
        own_grants(&mut bg);
        assert!(!bg.is_author(imported.author_id));
        assert!(
            !app.state
                .items()
                .check_access(&imported, "edit", &bg)
                .await
                .unwrap(),
            "own grants never reach the system account"
        );
    });
}

#[test]
fn background_work_reads_only_what_the_system_role_grants() {
    run_test(async {
        let app = shared_app().await;
        let system = service(app, ServiceKind::System).await;
        let draft = item_by(
            app,
            service(app, ServiceKind::Deleted).await,
            0,
            "bg95 draft",
        )
        .await;
        let items = app.state.items();

        // Being background grants nothing: an account whose role grants
        // nothing cannot read an unpublished item.
        let bare = UserContext::system(system, Vec::new());
        assert!(bare.is_background());
        assert!(!items.check_access(&draft, "view", &bare).await.unwrap());
        assert!(!items.check_access(&draft, "edit", &bare).await.unwrap());

        // Granting it makes it work.
        let granted = UserContext::system(system, vec!["view any content".to_string()]);
        assert!(items.check_access(&draft, "view", &granted).await.unwrap());
        assert!(!items.check_access(&draft, "edit", &granted).await.unwrap());
    });
}

#[test]
fn the_loaded_system_principal_holds_exactly_the_roles_grants() {
    run_test(async {
        let app = shared_app().await;
        let tenant = site(app, "grants").await;
        // The site's own `system` account holds the site's own `system` role.
        let on_site = |pool: sqlx::PgPool| async move {
            trovato_kernel::tenant_scope::scope(
                trovato_kernel::tenant_scope::Scope {
                    tenant,
                    network_host: false,
                },
                Box::pin(async move {
                    trovato_kernel::services::system_account::context(&pool)
                        .await
                        .unwrap()
                }),
            )
            .await
        };
        let ctx = on_site(app.db.clone()).await;
        assert!(matches!(ctx.actor(), Actor::System(_)));
        assert!(
            ctx.can("view any content"),
            "seeded with the network's grants"
        );

        // The grant is the role's: take it away and the principal loses it.
        sqlx::query(
            "DELETE FROM role_permissions WHERE permission = 'view any content' \
             AND role_id = (SELECT id FROM roles WHERE tenant_id = $1 AND local_name = 'system')",
        )
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let ctx = on_site(app.db.clone()).await;
        assert!(!ctx.can("view any content"));
        assert!(
            ctx.can("access content"),
            "the rest of the role is unchanged"
        );
    });
}

#[test]
fn a_network_system_account_grants_nothing_on_a_site() {
    run_test(async {
        let app = shared_app().await;
        let tenant = site(app, "isolation").await;
        let network = service(app, ServiceKind::System).await;
        let on_network = trovato_kernel::services::system_account::context_of(
            &app.db,
            network,
            trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        )
        .await
        .unwrap();
        assert!(on_network.can("view any content"));

        let on_site =
            trovato_kernel::services::system_account::context_of(&app.db, network, tenant)
                .await
                .unwrap();
        assert!(
            on_site.permissions.is_empty(),
            "a network service account holds nothing on a site, got {:?}",
            on_site.permissions
        );
    });
}

#[test]
fn a_command_run_as_a_user_holds_that_users_access_and_no_more() {
    run_test(async {
        let app = shared_app().await;
        let user = person(app, "bg95as").await;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(user)
            .fetch_one(&app.db)
            .await
            .unwrap();
        common::grant_via_role(app, user, &["view revisions"]).await;

        let ctx = trovato_kernel::services::operator::context_for(&app.state, Some(&name))
            .await
            .unwrap();
        assert_eq!(ctx.actor(), Actor::User(user));
        assert!(ctx.can("view revisions"));
        assert!(!ctx.can("delete revisions"), "no more than their roles");
        assert!(!ctx.is_admin());

        // Without `--as` the command is the system account.
        let system = trovato_kernel::services::operator::context_for(&app.state, None)
            .await
            .unwrap();
        assert!(matches!(system.actor(), Actor::System(_)));

        // A service account, or a name nobody has, cannot be acted as.
        let svc: String =
            sqlx::query_scalar("SELECT name FROM users WHERE service_kind = 'system' LIMIT 1")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(
            trovato_kernel::services::operator::context_for(&app.state, Some(&svc))
                .await
                .is_err()
        );
        assert!(
            trovato_kernel::services::operator::context_for(
                &app.state,
                Some("no such account bg95")
            )
            .await
            .is_err()
        );
    });
}

#[test]
fn a_deleted_accounts_content_belongs_to_the_deleted_user() {
    run_test(async {
        let app = shared_app().await;
        let author = person(app, "bg95gone").await;
        let item = item_by(app, author, 1, "bg95 kept after deletion").await;
        let deleted = service(app, ServiceKind::Deleted).await;

        // The deletion that keeps the writing (the "reassign" choice).
        let mut tx = app.db.begin().await.unwrap();
        User::reattribute_content(&mut tx, author).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(author)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let after = app.state.items().load(item.id).await.unwrap().unwrap();
        assert_eq!(after.author_id, deleted, "the content is kept");
        let owner = User::find_by_id(&app.db, after.author_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(owner.service_kind.as_deref(), Some("deleted"));
        assert_eq!(owner.name, "deleted user");
        assert_eq!(owner.status, 0, "blocked: nobody signs in as it");

        // A service account is never deleted by hand.
        let mut tx = app.db.begin().await.unwrap();
        assert!(User::delete_in(&mut tx, deleted).await.is_err());
    });
}

/// Migrate `pool` to just before the migration that drops `file_reference`
/// (BG15 part 6b), which the principals migration reads.
async fn migrate_to_before_the_drop(pool: &sqlx::PgPool) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let dropped = migrator
        .migrations
        .iter()
        .find(|m| {
            m.description
                .replace(' ', "_")
                .contains("drop_file_reference")
        })
        .map(|m| m.version)
        .expect("the migration that drops file_reference");
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < dropped)
        .cloned()
        .collect();
    migrator
        .run(pool)
        .await
        .expect("migrate the scratch database");
}

/// The migration, run again over rows a previous release left behind, on a
/// database of its own: it rewrites every tenant's rows, so it never runs
/// against the shared one another test is using.
#[test]
fn the_migration_moves_every_nil_authored_row_to_a_real_account() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg95_principals").await;
        migrate_to_before_the_drop(db.pool()).await;
        let pool = db.pool();
        let nil = Uuid::nil();
        let net = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let account = |kind: &'static str| async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM users WHERE tenant_id = $1 AND service_kind = $2",
            )
            .bind(net)
            .bind(kind)
            .fetch_one(pool)
            .await
            .expect("the service account")
        };
        let system = account("system").await;
        let deleted = account("deleted").await;
        sqlx::query("INSERT INTO item_type (type, label, plugin) VALUES ('bg95', 'BG95', 'core')")
            .execute(pool)
            .await
            .expect("a type");

        // An imported item (no revision), and an item a deleted account left
        // (with one), a comment, and a file, all authored by the nil id.
        let imported = Uuid::now_v7();
        let left = Uuid::now_v7();
        let comment = Uuid::now_v7();
        let file = Uuid::now_v7();
        let revision = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        for (id, title) in [(imported, "bg95 imported"), (left, "bg95 left")] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
                 stage_id, item_group_id, tenant_id) \
                 VALUES ($1, 'bg95', $2, $3, 1, '{}', $4, $4, $5, $1, $6)",
            )
            .bind(id)
            .bind(title)
            .bind(nil)
            .bind(now)
            .bind(live)
            .bind(net)
            .execute(pool)
            .await
            .expect("seed an item");
        }
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, tenant_id) \
             VALUES ($1, $2, $3, 'r', 1, '{}', $4, $5)",
        )
        .bind(revision)
        .bind(left)
        .bind(nil)
        .bind(now)
        .bind(net)
        .execute(pool)
        .await
        .expect("seed a revision");
        sqlx::query(
            "INSERT INTO comment (id, item_id, author_id, body, status, created, changed, tenant_id) \
             VALUES ($1, $2, $3, 'x', 1, $4, $4, $5)",
        )
        .bind(comment)
        .bind(left)
        .bind(nil)
        .bind(now)
        .bind(net)
        .execute(pool)
        .await
        .expect("seed a comment");
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed, tenant_id) \
             VALUES ($1, $2, 'a.txt', 'public://bg95-a.txt', 'text/plain', 1, 1, $3, $3, $4)",
        )
        .bind(file)
        .bind(nil)
        .bind(now)
        .bind(net)
        .execute(pool)
        .await
        .expect("seed a file");

        sqlx::raw_sql(MIGRATION)
            .execute(pool)
            .await
            .expect("rerun the migration");

        let author = |sql: &'static str, id: Uuid| async move {
            sqlx::query_scalar::<_, Uuid>(sql)
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        };
        assert_eq!(
            author("SELECT author_id FROM item WHERE id = $1", imported).await,
            system
        );
        assert_eq!(
            author("SELECT author_id FROM item WHERE id = $1", left).await,
            deleted
        );
        assert_eq!(
            author(
                "SELECT author_id FROM item_revision WHERE id = $1",
                revision
            )
            .await,
            deleted
        );
        assert_eq!(
            author("SELECT author_id FROM comment WHERE id = $1", comment).await,
            deleted
        );
        assert_eq!(
            author("SELECT owner_id FROM file_managed WHERE id = $1", file).await,
            deleted
        );

        // No row of the whole database keeps the nil id as author or owner.
        for (name, sql) in [
            (
                "item.author_id",
                "SELECT count(*) FROM item WHERE author_id = $1",
            ),
            (
                "item_revision.author_id",
                "SELECT count(*) FROM item_revision WHERE author_id = $1",
            ),
            (
                "comment.author_id",
                "SELECT count(*) FROM comment WHERE author_id = $1",
            ),
            (
                "file_managed.owner_id",
                "SELECT count(*) FROM file_managed WHERE owner_id = $1",
            ),
            (
                "config_revision.author_id",
                "SELECT count(*) FROM config_revision WHERE author_id = $1",
            ),
        ] {
            let left: i64 = sqlx::query_scalar(sql)
                .bind(nil)
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(left, 0, "{name} still names the nil id");
        }
    });
}

/// A role named `system` that a person holds, on the network or on a site,
/// stops the upgrade: it would otherwise gain what background work needs.
#[test]
fn the_migration_refuses_a_system_role_a_person_holds() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg95_system_role").await;
        migrate_to_before_the_drop(db.pool()).await;
        let pool = db.pool();
        let tenant = trovato_kernel::models::tenant::Tenant::create(pool, "bg95-held", "bg95-held")
            .await
            .expect("a site")
            .id;
        let person = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             VALUES ($1, 'bg95 person', '', 'bg95@example.com', 1, $2)",
        )
        .bind(person)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("a person on the site");
        sqlx::query("INSERT INTO user_tenant (user_id, tenant_id, is_active) VALUES ($1, $2, TRUE) ON CONFLICT DO NOTHING")
            .bind(person)
            .bind(tenant)
            .execute(pool)
            .await
            .expect("a member of the site");
        sqlx::query(
            "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) \
             SELECT $1, $2, id FROM roles WHERE tenant_id = $2 AND local_name = 'system'",
        )
        .bind(person)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("the person holds the site's system role");
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT rp.permission FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
             WHERE r.tenant_id = $1 AND r.local_name = 'system' ORDER BY 1",
        )
        .bind(tenant)
        .fetch_all(pool)
        .await
        .unwrap();

        let refused = sqlx::raw_sql(MIGRATION).execute(pool).await;
        assert!(
            refused.is_err(),
            "the migration must stop while a person holds a role named system"
        );
        let after: Vec<String> = sqlx::query_scalar(
            "SELECT rp.permission FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
             WHERE r.tenant_id = $1 AND r.local_name = 'system' ORDER BY 1",
        )
        .bind(tenant)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(held, after, "nothing is granted to the person's role");
    });
}

/// The service accounts never take a name a person already has: the first
/// free `(service)`, `(service 2)`, and so on.
#[test]
fn a_service_account_takes_the_first_free_name() {
    run_test(async {
        let app = shared_app().await;
        let tenant = site(app, "names").await;
        let mut tx = app.db.begin().await.unwrap();
        // The site as a previous release left it: no service accounts, and
        // people holding the names and their first fallback.
        sqlx::query("DELETE FROM users WHERE tenant_id = $1 AND service_kind IS NOT NULL")
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .unwrap();
        for name in [
            "system",
            "System (service)",
            "deleted user",
            "deleted user (service)",
        ] {
            sqlx::query(
                "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
                 VALUES ($1, $2, '', '', 1, $3)",
            )
            .bind(Uuid::now_v7())
            .bind(name)
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .expect("a person");
        }
        sqlx::query("SELECT seed_principals($1)")
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .expect("the accounts are made beside the people");
        let names: Vec<(String, String)> = sqlx::query_as(
            "SELECT service_kind, name FROM users WHERE tenant_id = $1 \
             AND service_kind IS NOT NULL ORDER BY service_kind",
        )
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(
            names,
            vec![
                (
                    "deleted".to_string(),
                    "deleted user (service 2)".to_string()
                ),
                ("system".to_string(), "system (service 2)".to_string()),
            ]
        );
        // Dropped: nothing of this is kept.
    });
}

/// The network `system` role keeps its name and stays, a site's is never
/// deleted through the site role service, and no person is ever given a site's.
#[test]
fn the_system_role_is_never_renamed_deleted_or_assigned_to_a_person() {
    run_test(async {
        let app = shared_app().await;
        let network: Uuid =
            sqlx::query_scalar("SELECT id FROM roles WHERE name = 'system' AND tenant_id IS NULL")
                .fetch_one(&app.db)
                .await
                .unwrap();
        // Each attempt in a transaction that is dropped, so a missing guard
        // cannot leave a changed role behind.
        let mut tx = app.db.begin().await.unwrap();
        assert!(
            trovato_kernel::models::Role::update(&mut *tx, network, "renamed bg95")
                .await
                .is_err(),
            "renaming the network system role"
        );
        drop(tx);
        let mut tx = app.db.begin().await.unwrap();
        assert!(
            trovato_kernel::models::Role::delete(&mut *tx, network)
                .await
                .is_err(),
            "deleting the network system role"
        );
        drop(tx);

        let tenant = site(app, "role").await;
        let machine: String = sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
            .bind(tenant)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(
            trovato_kernel::services::site_roles::delete_role(&app.db, &machine, "system")
                .await
                .is_err()
        );
        let name = common::username("bg95member");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = common::user_id_of(app, &name).await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        assert!(
            trovato_kernel::services::site_roles::add_member(&app.db, &machine, &name, &["system"])
                .await
                .is_err(),
            "a person is never given a site's system role"
        );
        let held: i64 =
            sqlx::query_scalar("SELECT count(*) FROM user_tenant_role WHERE user_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(held, 0);
    });
}

/// The `system` and `deleted user` accounts, each refusal on its own. Each
/// attempt runs in a transaction that is dropped, so a protection that is
/// missing cannot leave a changed account behind.
#[test]
fn a_service_account_cannot_be_deleted() {
    run_test(async {
        let app = shared_app().await;
        for kind in [ServiceKind::System, ServiceKind::Deleted] {
            let id = service(app, kind).await;
            let mut tx = app.db.begin().await.unwrap();
            assert!(User::delete_in(&mut tx, id).await.is_err());
        }
    });
}

#[test]
fn a_service_account_cannot_be_unblocked() {
    run_test(async {
        let app = shared_app().await;
        for kind in [ServiceKind::System, ServiceKind::Deleted] {
            let id = service(app, kind).await;
            let mut tx = app.db.begin().await.unwrap();
            let result = User::update_returning_before(
                &mut tx,
                id,
                trovato_kernel::models::user::UpdateUser {
                    status: Some(1),
                    ..Default::default()
                },
            )
            .await;
            assert!(result.is_err(), "unblocking {kind:?} must be refused");
        }
    });
}

#[test]
fn a_service_account_cannot_be_given_a_password() {
    run_test(async {
        let app = shared_app().await;
        for kind in [ServiceKind::System, ServiceKind::Deleted] {
            let id = service(app, kind).await;
            assert!(
                User::update_password(&app.db, id, "a-long-password-123")
                    .await
                    .is_err(),
                "a password for {kind:?} must be refused"
            );
            let user = User::find_by_id(&app.db, id).await.unwrap().unwrap();
            assert_eq!(user.pass, "");
        }
    });
}

#[test]
fn a_service_account_keeps_its_service_marker() {
    run_test(async {
        let app = shared_app().await;
        for kind in [ServiceKind::System, ServiceKind::Deleted] {
            let id = service(app, kind).await;
            let mut tx = app.db.begin().await.unwrap();
            let result = sqlx::query("UPDATE users SET service_kind = NULL WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await;
            assert!(result.is_err(), "clearing the marker of {kind:?}");
        }
    });
}

#[test]
fn the_system_account_keeps_the_system_role() {
    run_test(async {
        let app = shared_app().await;
        let system = service(app, ServiceKind::System).await;
        let role: Uuid =
            sqlx::query_scalar("SELECT id FROM roles WHERE name = 'system' AND tenant_id IS NULL")
                .fetch_one(&app.db)
                .await
                .unwrap();
        let mut tx = app.db.begin().await.unwrap();
        let result = trovato_kernel::models::Role::remove_from_user(&mut *tx, system, role).await;
        assert!(
            result.is_err(),
            "the system role stays on the system account"
        );
        drop(tx);
        let held: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_roles WHERE user_id = $1 AND role_id = $2",
        )
        .bind(system)
        .bind(role)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(held, 1);
    });
}

// ---------------------------------------------------------------------------
// Groups: background work is governed by group rules like anyone
// ---------------------------------------------------------------------------

/// A content type and a group type of it, removed with their groups and
/// items when the test ends.
struct Groups {
    doc: String,
    group_type: String,
    marker: String,
}

impl Groups {
    async fn new(
        app: &'static TestApp,
        visibility: GroupVisibility,
        roles: Vec<GroupRole>,
    ) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fixture = Self {
            doc: format!("bg95d{sfx}"),
            group_type: format!("bg95g{sfx}"),
            marker: format!("BG95grp{sfx}"),
        };
        let (doc, group_type, marker) = (
            fixture.doc.clone(),
            fixture.group_type.clone(),
            fixture.marker.clone(),
        );
        defer_cleanup(move || async move {
            let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
                .bind(format!("%{marker}%"))
                .fetch_all(&app.db)
                .await
                .unwrap_or_default();
            let _ = app.state.groups().delete_type(&group_type).await;
            let _ = sqlx::query(
                "DELETE FROM group_relationship WHERE group_id = ANY($1) \
                 OR (target_type = 'item' AND target_id = ANY($1))",
            )
            .bind(&ids)
            .execute(&app.db)
            .await;
            let _ = sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
                .bind(&ids)
                .execute(&app.db)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(&ids)
                .execute(&app.db)
                .await;
            for t in [&group_type, &doc] {
                let _ = trovato_kernel::models::ItemType::delete(&app.db, t).await;
            }
        });
        app.state
            .content_types()
            .create(
                &fixture.doc,
                "BG95 doc",
                None,
                serde_json::json!({ "fields": [] }),
            )
            .await
            .expect("create the content type");
        let mut t = GroupType::new(&fixture.group_type, "BG95 group", visibility);
        t.content_types = vec![GroupContentType {
            item_type: fixture.doc.clone(),
            cardinality: 1,
        }];
        t.roles = roles;
        app.state
            .groups()
            .save_type(&t)
            .await
            .expect("save the group type");
        fixture
    }

    /// A group holding one item of the content type by `author`, of `status`.
    async fn item_in_a_group(&self, app: &TestApp, author: Uuid, status: i16) -> Item {
        let creator =
            UserContext::administrator(service(app, ServiceKind::Deleted).await, Vec::new());
        let group = app
            .state
            .groups()
            .create_group(
                &self.group_type,
                &format!("{} group", self.marker),
                1,
                &creator,
            )
            .await
            .expect("create the group")
            .id;
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: self.doc.clone(),
                    title: format!("{} content", self.marker),
                    author_id: author,
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &creator,
            )
            .await
            .expect("create the item");
        app.state
            .groups()
            .add_content(group, item.id)
            .await
            .expect("add the item to the group");
        item
    }

    /// Whether `viewer` may view `item`, asked both ways: the single item
    /// decision and the listing's SQL. Asserts they agree.
    async fn sees(&self, app: &TestApp, item: &Item, viewer: &UserContext) -> bool {
        let items = app.state.items();
        let decided = items.check_access(item, "view", viewer).await.unwrap();
        let predicate = items
            .listing_group_predicate(viewer, Some(std::slice::from_ref(&self.doc)))
            .await;
        let listed = items
            .list_of_type(&self.doc, predicate.as_ref())
            .await
            .unwrap()
            .iter()
            .any(|i| i.id == item.id);
        assert_eq!(
            decided,
            listed,
            "the listing and the item decision disagree for {:?}",
            viewer.actor()
        );
        decided
    }
}

#[test]
fn background_work_reads_a_private_groups_item_only_when_its_role_grants_it() {
    run_test(async {
        let app = shared_app().await;
        let groups = Groups::new(app, GroupVisibility::Private, Vec::new()).await;
        let item = groups
            .item_in_a_group(app, service(app, ServiceKind::Deleted).await, 1)
            .await;
        let system = service(app, ServiceKind::System).await;

        // Viewing any content is not enough: the private group governs it.
        let without = UserContext::system(
            system,
            ["access content", "view any content"]
                .map(String::from)
                .to_vec(),
        );
        assert!(!groups.sees(app, &item, &without).await);

        // Granting the role `bypass group access` makes it work.
        let with = UserContext::system(
            system,
            ["access content", "view any content", "bypass group access"]
                .map(String::from)
                .to_vec(),
        );
        assert!(groups.sees(app, &item, &with).await);

        // The `system` account as loaded holds it, through its role.
        let loaded = trovato_kernel::services::system_account::context(&app.db)
            .await
            .unwrap();
        assert!(loaded.can("bypass group access"));
        assert!(groups.sees(app, &item, &loaded).await);
    });
}

#[test]
fn a_groups_own_grants_never_reach_the_system_account() {
    run_test(async {
        let app = shared_app().await;
        // Every signed in viewer holds "view own unpublished content" in the
        // group: the author of an unpublished item sees it, no one else does.
        let roles = vec![GroupRole {
            name: "signed_in".into(),
            label: "signed in".into(),
            scope: RoleScope::Outsider,
            site_roles: vec!["authenticated user".into()],
            admin: false,
            permissions: vec!["view group".into(), "view own unpublished content".into()],
        }];
        let groups = Groups::new(app, GroupVisibility::Public, roles).await;

        let system = service(app, ServiceKind::System).await;
        let by_system = groups.item_in_a_group(app, system, 0).await;
        let bg = UserContext::system(system, vec!["access content".to_string()]);
        assert!(
            !groups.sees(app, &by_system, &bg).await,
            "the system account is nobody's author, in the listing too"
        );

        // The control: a person who wrote one sees it both ways.
        let author = person(app, "bg95grpauthor").await;
        let own = groups.item_in_a_group(app, author, 0).await;
        let me = UserContext::authenticated(author, vec!["access content".to_string()]);
        assert!(groups.sees(app, &own, &me).await);
    });
}

// ---------------------------------------------------------------------------
// Files and the importer
// ---------------------------------------------------------------------------

#[test]
fn the_system_account_is_not_the_uploader_of_its_own_files() {
    run_test(async {
        let app = shared_app().await;
        let system = service(app, ServiceKind::System).await;
        let file = Uuid::now_v7();
        let uri = format!("public://bg95-{}.txt", file.simple());
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed, tenant_id) \
             VALUES ($1, $2, 'bg95.txt', $3, 'text/plain', 1, 1, $4, $4, $5)",
        )
        .bind(file)
        .bind(system)
        .bind(&uri)
        .bind(now)
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&app.db)
        .await
        .expect("an unreferenced file the system account owns");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(file)
                .execute(&pool)
                .await;
        });
        let items = app.state.items();
        let bare = UserContext::system(system, Vec::new());
        assert!(matches!(
            items.file_access(&uri, &bare).await.unwrap(),
            trovato_kernel::content::FileAccess::Denied
        ));
        let granted = UserContext::system(system, vec!["access files".to_string()]);
        assert!(matches!(
            items.file_access(&uri, &granted).await.unwrap(),
            trovato_kernel::content::FileAccess::Allowed { .. }
        ));
    });
}

#[test]
fn the_importer_gives_a_nil_author_to_the_deleted_user() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;
        let id = Uuid::now_v7();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        let line = serde_json::json!({
            "type": "item", "id": id, "item_type": "conference", "title": "bg95 nil author",
            "author_id": Uuid::nil(), "created": 1_767_225_600i64, "changed": 1_767_225_600i64,
            "fields": {"field_start_date": "2026-05-01", "field_end_date": "2026-05-02"},
        });
        trovato_kernel::import::import(&app.state, format!("{line}\n").as_bytes(), false)
            .await
            .expect("imported");
        // Read as the upgrade reads it: the content of an author who is gone.
        let author: Uuid = sqlx::query_scalar("SELECT author_id FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(author, service(app, ServiceKind::Deleted).await);
        let revision_authors: Vec<Uuid> =
            sqlx::query_scalar("SELECT author_id FROM item_revision WHERE item_id = $1")
                .bind(id)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert!(
            !revision_authors.contains(&Uuid::nil()),
            "{revision_authors:?}"
        );
    });
}

// ---------------------------------------------------------------------------
// The command line, end to end
// ---------------------------------------------------------------------------

/// Run the `trovato` binary against the shared database: its exit code and
/// everything it printed.
async fn cli(args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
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

async fn item_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
        == 1
}

async fn name_of(app: &TestApp, id: Uuid) -> String {
    sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// An item for a command to delete, authored by the network's `deleted user`.
async fn cli_target(app: &TestApp) -> Item {
    item_by(
        app,
        service(app, ServiceKind::Deleted).await,
        1,
        "bg95 cli target",
    )
    .await
}

/// The name of a person holding exactly `grants`, removed when the test ends.
async fn cli_person(app: &TestApp, label: &str, grants: &[&str]) -> String {
    let id = person(app, label).await;
    common::grant_via_role(app, id, grants).await;
    name_of(app, id).await
}

// Each command line test runs the binary once, so the tests start their
// processes side by side rather than one after another.

#[test]
fn a_command_as_a_person_who_may_not_delete_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let item = cli_target(app).await;
        let plain = cli_person(app, "bg95plain", &["access content"]).await;
        let (code, out) = cli(&["--as", &plain, "item", "delete", &item.id.to_string()]).await;
        assert_ne!(code, Some(0), "{out}");
        assert!(item_exists(app, item.id).await, "{out}");
    });
}

#[test]
fn a_command_on_stages_needs_the_named_accounts_publish_stages() {
    run_test(async {
        let app = shared_app().await;
        let plain = cli_person(app, "bg95nostage", &["access content"]).await;
        let (code, out) = cli(&["--as", &plain, "stage", "list"]).await;
        assert_ne!(code, Some(0), "{out}");
        assert!(out.contains("publish stages"), "{out}");
    });
}

#[test]
fn a_command_as_a_person_who_may_delete_deletes() {
    run_test(async {
        let app = shared_app().await;
        let item = cli_target(app).await;
        let deleter = cli_person(
            app,
            "bg95deleter",
            &["access content", "delete any content"],
        )
        .await;
        let (code, out) = cli(&["--as", &deleter, "item", "delete", &item.id.to_string()]).await;
        assert_eq!(code, Some(0), "{out}");
        assert!(!item_exists(app, item.id).await, "{out}");
    });
}

/// A site holding one item authored by its own `deleted user`, whose `system`
/// role holds no delete grant (the network's `system` role may delete, and
/// must not reach the site). Returns the site and the item.
async fn site_item_without_system_delete(app: &TestApp, label: &str) -> (Uuid, Uuid) {
    app.ensure_conference_type().await;
    let tenant = site(app, label).await;
    let author: Uuid = sqlx::query_scalar(
        "SELECT id FROM users WHERE tenant_id = $1 AND service_kind = 'deleted'",
    )
    .bind(tenant)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let item = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
         stage_id, item_group_id, tenant_id) \
         VALUES ($1, 'conference', 'bg95 site item', $2, 1, '{}', $3, $3, $4, $1, $5)",
    )
    .bind(item)
    .bind(author)
    .bind(now)
    .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
    .bind(tenant)
    .execute(&app.db)
    .await
    .expect("an item on the site");
    let revoked = sqlx::query(
        "DELETE FROM role_permissions WHERE permission LIKE 'delete %' \
         AND role_id = (SELECT id FROM roles WHERE tenant_id = $1 AND local_name = 'system')",
    )
    .bind(tenant)
    .execute(&app.db)
    .await
    .unwrap()
    .rows_affected();
    assert!(revoked > 0, "the site's system role held a delete grant");
    (tenant, item)
}

#[test]
fn a_command_on_a_sites_item_acts_as_that_sites_system_account() {
    run_test(async {
        let app = shared_app().await;
        let (_, item) = site_item_without_system_delete(app, "cli").await;
        let (code, out) = cli(&["item", "delete", &item.to_string()]).await;
        assert_ne!(code, Some(0), "{out}");
        assert!(item_exists(app, item).await, "{out}");
    });
}

#[test]
fn a_command_on_a_sites_item_holds_that_sites_system_grants() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, item) = site_item_without_system_delete(app, "cligrant").await;
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT id, 'delete any content' FROM roles WHERE tenant_id = $1 AND local_name = 'system'",
        )
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let (code, out) = cli(&["item", "delete", &item.to_string()]).await;
        assert_eq!(code, Some(0), "{out}");
        assert!(!item_exists(app, item).await, "{out}");
    });
}

/// A network item type, named for the run, removed when the test ends.
fn owned_type_name() -> String {
    format!("bg106e_{}", &Uuid::now_v7().simple().to_string()[16..])
}

async fn insert_type(conn: &mut sqlx::PgConnection, name: &str) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'BG106e', 'Lock order fixture', true, 'Title', 'core', '{}'::jsonb)",
    )
    .bind(name)
    .execute(conn)
    .await
    .expect("insert the type");
}

/// Starts one statement deleting both `sites` on a connection of its own, and
/// returns once that statement is waiting for a lock: the lock it waits for,
/// as `(locktype, classid, objid)`, whether `holder` (a backend pid) is among
/// those it waits for, and the statement's handle.
async fn delete_sites_until_it_waits(
    app: &TestApp,
    sites: [Uuid; 2],
    holder: i32,
) -> (
    (String, Option<i64>, Option<i64>),
    bool,
    tokio::task::JoinHandle<Result<u64, sqlx::Error>>,
) {
    let mut deleter = app.db.acquire().await.expect("a connection to delete with");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *deleter)
        .await
        .expect("its backend pid");
    let delete = tokio::spawn(async move {
        sqlx::query("DELETE FROM tenant WHERE id = ANY($1)")
            .bind(sites.to_vec())
            .execute(&mut *deleter)
            .await
            .map(|done| done.rows_affected())
    });
    // A cap that only catches a hang: the statement blocks at once.
    for _ in 0..3000 {
        let waiting: Option<(String, Option<i64>, Option<i64>, Vec<i32>)> = sqlx::query_as(
            "SELECT locktype, classid::bigint, objid::bigint, pg_blocking_pids($1) \
             FROM pg_locks WHERE pid = $1 AND NOT granted",
        )
        .bind(pid)
        .fetch_optional(&app.db)
        .await
        .expect("read pg_locks");
        if let Some((locktype, classid, objid, blockers)) = waiting {
            return (
                (locktype, classid, objid),
                blockers.contains(&holder),
                delete,
            );
        }
        assert!(!delete.is_finished(), "deleting the sites never waited");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("deleting the sites never waited for a lock");
}

/// The advisory lock a statement deleting sites takes alone before it locks
/// any row, and that every writer of every site's `system` grants takes
/// shared (`tenant_delete_waits_for_grants`). A test asserts the deletion
/// waits for it and for its own transaction: another test's type write may
/// hold the same lock at the same time.
const SITE_DELETE_LOCK: (&str, Option<i64>, Option<i64>) = ("advisory", Some(96), Some(1));

/// Making a network type grants every site's `system` role and locks each in
/// the order it scans them; a statement deleting several sites locks them site
/// by site. The deletion waits for the type at its first step, before any row,
/// so the two never deadlock.
#[test]
fn deleting_sites_waits_for_a_type_being_made_before_it_locks_a_role() {
    run_test(async {
        let app = shared_app().await;
        let sites = [
            site(app, "grantwait-a").await,
            site(app, "grantwait-b").await,
        ];
        let name = owned_type_name();
        {
            let (pool, name) = (app.db.clone(), name.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                    .bind(&name)
                    .execute(&pool)
                    .await;
            });
        }
        let mut making = app.db.begin().await.expect("begin making the type");
        insert_type(&mut making, &name).await;

        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *making)
            .await
            .expect("the type writer's backend pid");
        let (waits_for, by_holder, delete) = delete_sites_until_it_waits(app, sites, holder).await;
        let waits_for = (waits_for.0.as_str(), waits_for.1, waits_for.2);
        making.commit().await.expect("commit the type");
        let deleted = delete
            .await
            .expect("the deletion's task")
            .expect("delete the sites");

        assert_eq!((waits_for, by_holder), (SITE_DELETE_LOCK, true));
        assert_eq!(deleted, 2);
    });
}

/// Deleting a network type revokes every site's `system` grant for it in the
/// order it scans them; a statement deleting several sites deletes their
/// grants site by site. The deletion of the sites waits for the type's at its
/// first step, before any row, so the two never deadlock.
#[test]
fn deleting_sites_waits_for_a_type_being_deleted_before_it_locks_a_grant() {
    run_test(async {
        let app = shared_app().await;
        let sites = [
            site(app, "revokewait-a").await,
            site(app, "revokewait-b").await,
        ];
        let name = owned_type_name();
        {
            let (pool, name) = (app.db.clone(), name.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                    .bind(&name)
                    .execute(&pool)
                    .await;
            });
        }
        let mut conn = app.db.acquire().await.expect("a connection");
        insert_type(&mut conn, &name).await;
        drop(conn);
        let granted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
             WHERE rp.permission = 'create ' || $1 || ' content' AND r.tenant_id = ANY($2)",
        )
        .bind(&name)
        .bind(sites.to_vec())
        .fetch_one(&app.db)
        .await
        .expect("count the sites' grants");
        assert_eq!(
            granted, 2,
            "each site's system role holds the new type's grant"
        );

        let mut deleting = app.db.begin().await.expect("begin deleting the type");
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&name)
            .execute(&mut *deleting)
            .await
            .expect("delete the type");

        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *deleting)
            .await
            .expect("the type writer's backend pid");
        let (waits_for, by_holder, delete) = delete_sites_until_it_waits(app, sites, holder).await;
        let waits_for = (waits_for.0.as_str(), waits_for.1, waits_for.2);
        deleting.commit().await.expect("commit the type's deletion");
        let deleted = delete
            .await
            .expect("the deletion's task")
            .expect("delete the sites");

        assert_eq!((waits_for, by_holder), (SITE_DELETE_LOCK, true));
        assert_eq!(deleted, 2);
    });
}
