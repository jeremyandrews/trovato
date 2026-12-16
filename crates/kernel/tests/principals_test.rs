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

/// The migration, run again over rows a previous release left behind.
#[test]
fn the_migration_moves_every_nil_authored_row_to_a_real_account() {
    run_test(async {
        let app = shared_app().await;
        let nil = Uuid::nil();
        let system = service(app, ServiceKind::System).await;
        let deleted = service(app, ServiceKind::Deleted).await;
        app.ensure_conference_type().await;
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let net = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;

        // An imported item (no revision), and an item a deleted account left
        // (with one), a comment, and a file, all authored by the nil id.
        let imported = Uuid::now_v7();
        let left = Uuid::now_v7();
        let comment = Uuid::now_v7();
        let file = Uuid::now_v7();
        let revision = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for (sql, id) in [
                ("DELETE FROM comment WHERE id = $1", comment),
                ("DELETE FROM file_managed WHERE id = $1", file),
                ("DELETE FROM item WHERE id = $1", left),
                ("DELETE FROM item WHERE id = $1", imported),
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&pool).await;
            }
        });
        for (id, title) in [(imported, "bg95 imported"), (left, "bg95 left")] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
                 stage_id, item_group_id, tenant_id) \
                 VALUES ($1, 'conference', $2, $3, 1, '{}', $4, $4, $5, $1, $6)",
            )
            .bind(id)
            .bind(title)
            .bind(nil)
            .bind(now)
            .bind(live)
            .bind(net)
            .execute(&app.db)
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
        .execute(&app.db)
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
        .execute(&app.db)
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
        .execute(&app.db)
        .await
        .expect("seed a file");

        sqlx::raw_sql(MIGRATION)
            .execute(&app.db)
            .await
            .expect("rerun the migration");

        let author = |sql: &'static str, id: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(sql)
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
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
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(left, 0, "{name} still names the nil id");
        }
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
