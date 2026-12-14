#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Administrator is an ordinary role with an every permission property (BG94).
//!
//! No account is special by a flag, an id or its creation order: a user holds
//! every permission when, and only when, they hold a role with
//! `roles.is_admin`. These tests run against scratch databases, each made by
//! the real migrations, so the whole administrator population of the database
//! is the test's own (the shared fixture database has other tests' administrators
//! in it, which would hide a last administrator refusal).
//!
//! Requires Postgres (a user allowed to create a database). Touches no other
//! database, and drops each scratch one when it ends.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::metrics::Metrics;
use trovato_kernel::models::role::LastAdministrator;
use trovato_kernel::models::user::UpdateUser;
use trovato_kernel::models::{Role, User};
use trovato_kernel::permissions::PermissionService;
use trovato_kernel::services::audit::AuditTrail;
use trovato_kernel::services::role::RoleService;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// A migrated scratch database with the services these tests drive.
struct World {
    _scratch: ScratchDb,
    pool: PgPool,
    permissions: PermissionService,
    roles: RoleService,
}

async fn world(label: &str) -> World {
    trovato_test_utils::env::load_dotenv();
    let scratch = ScratchDb::create(label).await;
    trovato_kernel::db::run_migrations(scratch.pool())
        .await
        .expect("migrate");
    let pool = scratch.pool().clone();
    let permissions = PermissionService::new(
        pool.clone(),
        Duration::from_secs(60),
        Arc::new(Metrics::new()),
    );
    let audit = AuditTrail::offline(pool.clone()).await;
    let roles = RoleService::new(pool.clone(), permissions.clone(), audit);
    World {
        _scratch: scratch,
        pool,
        permissions,
        roles,
    }
}

/// An account with no role at all, active (`status` 1) or blocked.
async fn account(pool: &PgPool, id: Uuid, name: &str, status: i16) -> User {
    sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, 'x', $3, $4)")
        .bind(id)
        .bind(name)
        .bind(format!("{name}@example.invalid"))
        .bind(status)
        .execute(pool)
        .await
        .expect("insert the account");
    User::find_by_id(pool, id)
        .await
        .expect("load the account")
        .expect("the account exists")
}

async fn administrator_role(pool: &PgPool) -> Role {
    Role::find_by_name(pool, "administrator")
        .await
        .expect("look the role up")
        .expect("the migration creates the administrator role")
}

async fn hold(pool: &PgPool, user: Uuid, role: Uuid) {
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(user)
        .bind(role)
        .execute(pool)
        .await
        .expect("assign the role");
}

fn refusal(error: &anyhow::Error) -> &LastAdministrator {
    error
        .downcast_ref::<LastAdministrator>()
        .unwrap_or_else(|| panic!("expected the last administrator refusal, got: {error:#}"))
}

/// A permission no role, kernel or plugin declares, so only "every
/// permission" can pass it.
const UNDECLARED: &str = "a permission nothing declares";

#[tokio::test]
async fn a_user_with_only_the_administrator_role_passes_every_permission_check() {
    let w = world("bg94_admin").await;
    let role = administrator_role(&w.pool).await;
    assert!(role.is_admin, "the administrator role carries the property");
    let user = account(&w.pool, Uuid::now_v7(), "only_admin", 1).await;
    hold(&w.pool, user.id, role.id).await;

    for permission in ["administer site", "edit any content", "use ai", UNDECLARED] {
        assert!(
            w.permissions
                .user_has_permission(&user, permission)
                .await
                .unwrap(),
            "the administrator role alone must pass `{permission}`"
        );
    }
    let context = w.permissions.user_context(&user).await.unwrap();
    assert!(context.is_admin());
    assert!(context.can(UNDECLARED));
    assert!(
        context.roles().iter().any(|r| r == "administrator"),
        "the role is listed with the user's roles like any other: {:?}",
        context.roles()
    );
}

#[tokio::test]
async fn a_user_with_no_administrator_role_passes_none_whatever_their_id_or_order() {
    let w = world("bg94_none").await;
    // The lowest possible ids, the oldest account, the first account made:
    // none of it grants anything.
    let low = Uuid::from_u128(1);
    let first = account(&w.pool, low, "user_one", 1).await;
    let second = account(&w.pool, Uuid::now_v7(), "user_two", 1).await;
    let ordinary = administrator_role(&w.pool).await;
    assert!(ordinary.is_admin);
    // A role that is not an administrator role, granting one permission.
    let editor = w.roles.create("editor").await.unwrap();
    assert!(!editor.is_admin);
    w.roles
        .add_permission(editor.id, "edit any content")
        .await
        .unwrap();
    hold(&w.pool, second.id, editor.id).await;

    for user in [&first, &second] {
        for permission in ["administer site", "administer users", UNDECLARED] {
            assert!(
                !w.permissions
                    .user_has_permission(user, permission)
                    .await
                    .unwrap(),
                "{} holds no administrator role and must fail `{permission}`",
                user.name
            );
        }
        assert!(!w.permissions.user_context(user).await.unwrap().is_admin());
    }
    assert!(
        w.permissions
            .user_has_permission(&second, "edit any content")
            .await
            .unwrap(),
        "what their role grants still passes"
    );
    assert!(
        !w.permissions
            .user_has_permission(&first, "edit any content")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn removing_the_role_from_the_last_administrator_is_refused_with_its_reason() {
    let w = world("bg94_remove").await;
    let role = administrator_role(&w.pool).await;
    let only = account(&w.pool, Uuid::now_v7(), "only", 1).await;
    hold(&w.pool, only.id, role.id).await;

    let error = w
        .roles
        .remove_from_user(only.id, role.id)
        .await
        .expect_err("the last administrator keeps the role");
    assert!(
        refusal(&error)
            .to_string()
            .contains("no active user holding an administrator role"),
        "{error:#}"
    );
    let still: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_roles WHERE user_id = $1")
        .bind(only.id)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(still, 1, "the refused removal changed nothing");

    // With a second active holder it is allowed.
    let other = account(&w.pool, Uuid::now_v7(), "other", 1).await;
    hold(&w.pool, other.id, role.id).await;
    w.roles.remove_from_user(only.id, role.id).await.unwrap();
}

#[tokio::test]
async fn blocking_or_deleting_the_last_active_administrator_is_refused() {
    let w = world("bg94_block").await;
    let role = administrator_role(&w.pool).await;
    let first = account(&w.pool, Uuid::now_v7(), "first", 1).await;
    let second = account(&w.pool, Uuid::now_v7(), "second", 1).await;
    hold(&w.pool, first.id, role.id).await;
    hold(&w.pool, second.id, role.id).await;

    let block = |id: Uuid| {
        let pool = w.pool.clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            User::update_returning_before(
                &mut conn,
                id,
                UpdateUser {
                    status: Some(0),
                    ..Default::default()
                },
            )
            .await
        }
    };
    block(first.id).await.expect("one of two may be blocked");
    let error = block(second.id)
        .await
        .expect_err("the last active administrator cannot be blocked");
    assert!(refusal(&error).to_string().contains("blocking this user"));
    let status: i16 = sqlx::query_scalar("SELECT status FROM users WHERE id = $1")
        .bind(second.id)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(status, 1, "the refused block was not applied");

    // The blocked holder does not count, so deleting the active one is refused.
    let mut tx = w.pool.begin().await.unwrap();
    let error = User::delete_in(&mut tx, second.id)
        .await
        .expect_err("the last active administrator cannot be deleted");
    assert!(refusal(&error).to_string().contains("deleting this user"));
    tx.rollback().await.unwrap();
    let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
        .bind(second.id)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(alive, 1);
}

#[tokio::test]
async fn deleting_the_last_administrator_role_or_unticking_it_is_refused() {
    let w = world("bg94_role").await;
    let role = administrator_role(&w.pool).await;
    let only = account(&w.pool, Uuid::now_v7(), "only", 1).await;
    hold(&w.pool, only.id, role.id).await;

    let error = w
        .roles
        .delete(role.id)
        .await
        .expect_err("the last administrator role is kept");
    assert!(refusal(&error).to_string().contains("deleting this role"));
    let error = w
        .roles
        .update_with(role.id, "administrator", Some(false))
        .await
        .expect_err("the property stays on the last administrator role");
    assert!(
        refusal(&error)
            .to_string()
            .contains("unticking the every permission setting")
    );
    assert!(administrator_role(&w.pool).await.is_admin);

    // A second administrator role makes either change allowed.
    let second = w.roles.create_with("operators", true).await.unwrap();
    assert!(second.is_admin);
    let other = account(&w.pool, Uuid::now_v7(), "other", 1).await;
    hold(&w.pool, other.id, second.id).await;
    let updated = w
        .roles
        .update_with(role.id, "administrator", Some(false))
        .await
        .unwrap()
        .expect("the role exists");
    assert!(!updated.is_admin);
}

#[tokio::test]
async fn a_site_with_no_administrator_is_never_refused_other_changes() {
    // A fresh database, before the installer: nobody holds the role, and
    // changes that touch no administrator are not held back by the guard.
    let w = world("bg94_fresh").await;
    let user = account(&w.pool, Uuid::now_v7(), "plain", 1).await;
    let role = w.roles.create("plain role").await.unwrap();
    hold(&w.pool, user.id, role.id).await;
    w.roles.remove_from_user(user.id, role.id).await.unwrap();
    assert!(w.roles.delete(role.id).await.unwrap());
}

#[tokio::test]
async fn the_ai_budget_of_an_administrator_comes_from_the_administrator_roles_row() {
    use std::collections::HashMap;
    use trovato_kernel::services::ai_token_budget::{
        AiTokenBudgetService, BudgetAction, BudgetConfig, BudgetPeriod,
    };

    let w = world("bg94_budget").await;
    let admin_role = administrator_role(&w.pool).await;
    let user = account(&w.pool, Uuid::now_v7(), "budgeted", 1).await;
    hold(&w.pool, user.id, admin_role.id).await;

    // The role keyed screen lists the administrator role like any other.
    let listed = w.roles.list().await.unwrap();
    assert!(
        listed
            .iter()
            .any(|r| r.name == "administrator" && r.is_admin),
        "the role list (and so the AI budgets table) includes the administrator role"
    );

    // A per role limit on the administrator role is what the administrator
    // gets: it used to fall back to their other roles, because the role was
    // not one.
    let budget = AiTokenBudgetService::new(w.pool.clone());
    budget
        .save_config(&BudgetConfig {
            period: BudgetPeriod::Monthly,
            action_on_limit: BudgetAction::Deny,
            defaults: HashMap::from([(
                "provider-x".to_string(),
                HashMap::from([("administrator".to_string(), 1234u64)]),
            )]),
            plugin_defaults: HashMap::new(),
            plugin_cost_defaults: HashMap::new(),
        })
        .await
        .unwrap();
    let check = budget
        .check_budget(&w.pool, user.id, "provider-x")
        .await
        .unwrap();
    assert_eq!(
        check.limit, 1234,
        "the limit is the administrator role's row"
    );
}

#[tokio::test]
async fn a_role_with_is_admin_round_trips_through_config_export_and_import() {
    let w = world("bg94_config").await;
    let admin = administrator_role(&w.pool).await;
    let holder = account(&w.pool, Uuid::now_v7(), "holder", 1).await;
    hold(&w.pool, holder.id, admin.id).await;
    let plain = w.roles.create("plain config role").await.unwrap();

    let storage = DirectConfigStorage::new(w.pool.clone());
    let dir = tempfile::tempdir().unwrap();
    trovato_kernel::config_storage::yaml::export_config(&storage, &w.pool, dir.path(), false)
        .await
        .expect("export");
    let written = std::fs::read_to_string(dir.path().join(format!("role.{}.yml", admin.id)))
        .expect("the administrator role is exported");
    assert!(
        written.contains("is_admin: true"),
        "export writes the property:\n{written}"
    );

    // Clear it behind the importer's back, then import: the file restores it.
    sqlx::query("UPDATE roles SET is_admin = false WHERE id = $1")
        .bind(admin.id)
        .execute(&w.pool)
        .await
        .unwrap();
    // A second administrator so the importer's own guard has nothing to say.
    let other = w.roles.create_with("config admins", true).await.unwrap();
    let second = account(&w.pool, Uuid::now_v7(), "second", 1).await;
    hold(&w.pool, second.id, other.id).await;
    trovato_kernel::config_storage::yaml::import_config(&storage, &w.pool, dir.path(), false)
        .await
        .expect("import");
    assert!(administrator_role(&w.pool).await.is_admin);
    let plain_after = Role::find_by_id(&w.pool, plain.id).await.unwrap().unwrap();
    assert!(!plain_after.is_admin, "an ordinary role stays ordinary");
}

#[tokio::test]
async fn an_import_that_would_take_the_last_administrator_role_is_refused() {
    let w = world("bg94_import").await;
    let admin = administrator_role(&w.pool).await;
    let holder = account(&w.pool, Uuid::now_v7(), "holder", 1).await;
    hold(&w.pool, holder.id, admin.id).await;

    let storage = DirectConfigStorage::new(w.pool.clone());
    let mut imported = admin.clone();
    imported.is_admin = false;
    use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage};
    let error = storage
        .save(&ConfigEntity::Role(imported))
        .await
        .expect_err("config import may not unset the last administrator role");
    refusal(&error);
    assert!(administrator_role(&w.pool).await.is_admin);
}

/// On a hosted network a network role with `is_admin` grants nothing on a
/// blog's host (BG56 V5, as `users.is_admin` never did), while a blog's own
/// role with it grants the blog's permissions on that blog and no network
/// only one.
#[tokio::test]
async fn a_network_administrator_role_grants_nothing_on_a_blog_host() {
    use trovato_kernel::tenant_scope::{Scope, scope};

    let w = world("bg94_blog").await;
    let network_admin = administrator_role(&w.pool).await;
    let operator = account(&w.pool, Uuid::now_v7(), "operator", 1).await;
    hold(&w.pool, operator.id, network_admin.id).await;

    // Off a blog the operator holds everything.
    assert!(
        w.permissions
            .user_has_permission(&operator, "administer site")
            .await
            .unwrap()
    );

    let blog = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'blog', 'blogone')")
        .bind(blog)
        .execute(&w.pool)
        .await
        .expect("the blog");
    let on_blog = Scope {
        tenant: blog,
        network_host: false,
    };
    w.permissions.invalidate_all();
    scope(on_blog, async {
        for permission in ["administer site", "edit any content", UNDECLARED] {
            assert!(
                !w.permissions
                    .user_has_permission(&operator, permission)
                    .await
                    .unwrap(),
                "a network administrator role grants `{permission}` on no blog's host"
            );
        }
        let context = w.permissions.user_context(&operator).await.unwrap();
        assert!(!context.is_admin());
        assert!(!context.can("administer site"));
    })
    .await;

    // A blog's own role with the property: everything the blog may hold,
    // never what no blog role may.
    let member = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, 'blogger', 'x', 'blogger@example.invalid', 1, $2)",
    )
    .bind(member)
    .bind(blog)
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_tenant (user_id, tenant_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(member)
    .bind(blog)
    .execute(&w.pool)
    .await
    .unwrap();
    let blog_role = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO roles (id, name, local_name, tenant_id, is_admin) \
         VALUES ($1, $2, 'boss', $3, true)",
    )
    .bind(blog_role)
    .bind(format!("boss@{blog}"))
    .bind(blog)
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3)")
        .bind(member)
        .bind(blog)
        .bind(blog_role)
        .execute(&w.pool)
        .await
        .unwrap();
    let blogger = User::find_by_id(&w.pool, member).await.unwrap().unwrap();
    w.permissions.invalidate_all();
    scope(on_blog, async {
        assert!(
            w.permissions
                .user_has_permission(&blogger, "edit any content")
                .await
                .unwrap(),
            "the blog's own administrator role grants the blog's permissions"
        );
        assert!(
            !w.permissions
                .user_has_permission(&blogger, "administer site")
                .await
                .unwrap(),
            "and never a network only one"
        );
    })
    .await;
    // The same role is nothing off its blog.
    w.permissions.invalidate_all();
    assert!(
        !w.permissions
            .user_has_permission(&blogger, "edit any content")
            .await
            .unwrap()
    );
}

/// A config delete of the last administrator role is refused like any other
/// way of deleting it.
#[tokio::test]
async fn a_config_delete_of_the_last_administrator_role_is_refused() {
    use trovato_kernel::config_storage::ConfigStorage;

    let w = world("bg94_cfgdel").await;
    let admin = administrator_role(&w.pool).await;
    let holder = account(&w.pool, Uuid::now_v7(), "holder", 1).await;
    hold(&w.pool, holder.id, admin.id).await;

    let storage = DirectConfigStorage::new(w.pool.clone());
    let error = storage
        .delete("role", &admin.id.to_string())
        .await
        .expect_err("the last administrator role is kept");
    refusal(&error);
    assert!(Role::find_by_id(&w.pool, admin.id).await.unwrap().is_some());
}

/// A blog's own administrator role is not the network's: the gate the
/// network's admin screens use (`require_admin`) does not open for it.
#[tokio::test]
async fn a_blog_administrator_is_not_a_network_administrator() {
    use trovato_kernel::tenant_scope::{Scope, scope};

    let w = world("bg94_blogadm").await;
    let blog = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'blog', 'blogtwo')")
        .bind(blog)
        .execute(&w.pool)
        .await
        .unwrap();
    let member = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, 'bloggerb', 'x', 'bloggerb@example.invalid', 1, $2)",
    )
    .bind(member)
    .bind(blog)
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_tenant (user_id, tenant_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(member)
    .bind(blog)
    .execute(&w.pool)
    .await
    .unwrap();
    let role = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO roles (id, name, local_name, tenant_id, is_admin) \
         VALUES ($1, $2, 'boss', $3, true)",
    )
    .bind(role)
    .bind(format!("boss@{blog}"))
    .bind(blog)
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3)")
        .bind(member)
        .bind(blog)
        .bind(role)
        .execute(&w.pool)
        .await
        .unwrap();
    let blogger = User::find_by_id(&w.pool, member).await.unwrap().unwrap();
    let on_blog = Scope {
        tenant: blog,
        network_host: false,
    };
    scope(on_blog, async {
        assert!(
            !w.permissions.is_administrator(&blogger).await,
            "a blog's administrator role does not pass the network's administrator gate"
        );
        assert!(
            !w.permissions
                .user_context(&blogger)
                .await
                .unwrap()
                .is_network_admin(),
            "the bypasses that reach across tenants never open for a blog's administrator"
        );
        assert!(
            w.permissions
                .user_has_permission(&blogger, "edit any content")
                .await
                .unwrap()
        );
    })
    .await;
}

/// Two administrators removed at once: the guard serializes them, so exactly
/// one removal wins and one active holder survives, the loser refused with
/// its reason.
#[tokio::test]
async fn competing_removals_of_the_last_two_administrators_leave_one() {
    let w = world("bg94_race").await;
    let role = administrator_role(&w.pool).await;
    let a = account(&w.pool, Uuid::now_v7(), "racea", 1).await;
    let b = account(&w.pool, Uuid::now_v7(), "raceb", 1).await;
    hold(&w.pool, a.id, role.id).await;
    hold(&w.pool, b.id, role.id).await;

    let (ra, rb) = tokio::join!(
        w.roles.remove_from_user(a.id, role.id),
        w.roles.remove_from_user(b.id, role.id)
    );
    assert_eq!(
        ra.is_ok() as u8 + rb.is_ok() as u8,
        1,
        "exactly one removal wins: {ra:?} {rb:?}"
    );
    let loser = ra.err().or(rb.err()).expect("one was refused");
    assert!(refusal(&loser).to_string().contains("no active user"));
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_roles WHERE role_id = $1")
        .bind(role.id)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(left, 1);
}

/// A rename that does not carry the setting keeps it, and the setting cannot
/// be turned on for a built-in role.
#[tokio::test]
async fn a_rename_keeps_the_setting_and_a_built_in_role_cannot_take_it() {
    let w = world("bg94_keep").await;
    let role = administrator_role(&w.pool).await;
    let renamed = w
        .roles
        .update_with(role.id, "administrator", None)
        .await
        .unwrap()
        .unwrap();
    assert!(renamed.is_admin, "no setting given leaves it as it was");

    let error = w
        .roles
        .update_with(
            trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID,
            "authenticated user",
            Some(true),
        )
        .await
        .expect_err("a built-in role is nobody's assignment");
    assert!(error.to_string().contains("built-in"), "{error:#}");
}

/// Installing does not promote the members of an ordinary role that already
/// has the name; it makes a role of a free name instead.
#[tokio::test]
async fn the_installer_does_not_promote_an_occupied_ordinary_administrator_role() {
    let w = world("bg94_install").await;
    sqlx::query("UPDATE roles SET is_admin = false WHERE name = 'administrator'")
        .execute(&w.pool)
        .await
        .unwrap();
    let role = administrator_role(&w.pool).await;
    let member = account(&w.pool, Uuid::now_v7(), "ordinary", 1).await;
    hold(&w.pool, member.id, role.id).await;

    let mut conn = w.pool.acquire().await.unwrap();
    let chosen = trovato_kernel::services::install::administrator_role_in(&mut conn)
        .await
        .unwrap();
    assert_ne!(chosen, role.id);
    assert!(
        Role::find_by_id(&w.pool, chosen)
            .await
            .unwrap()
            .unwrap()
            .is_admin
    );
    assert!(
        !administrator_role(&w.pool).await.is_admin,
        "the members of the ordinary role keep what they had"
    );
}
