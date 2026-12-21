#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A user can be put in a role.
//!
//! On the 0.102.0 run there was no way to do it at all: neither the user edit
//! form nor the CLI offered role membership, so putting `netadmin` into
//! `network_admin` was done with SQL. `user_roles` has always existed and
//! `RoleService::assign_to_user` has always been there; nothing called them.
//!
//! Two paths now do: checkboxes on the user edit form, and
//! `trovato user role-add` / `role-remove` on the CLI.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app, test_ip_for};
use trovato_kernel::models::Role;
use uuid::Uuid;

async fn get(app: &TestApp, cookies: &str, path: &str, bucket: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", test_ip_for(bucket))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn post(app: &TestApp, cookies: &str, path: &str, body: String, bucket: &str) -> StatusCode {
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(bucket))
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

/// `_token=…&_form_build_id=…` of the form the page at `path` serves: the
/// user form on an edit page, the delete form on a delete confirmation.
async fn csrf_token(app: &TestApp, cookies: &str, path: &str, bucket: &str) -> String {
    let (status, html) = get(app, cookies, path, bucket).await;
    assert_eq!(status, StatusCode::OK, "cannot read a form from {path}");
    let form_id = if path.ends_with("/delete") {
        "user_delete_form"
    } else {
        "user_form"
    };
    common::form_fields(&html, form_id)
}

async fn user_id_of(app: &TestApp, name: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("user exists")
}

async fn roles_of(app: &TestApp, user_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT r.name FROM roles r JOIN user_roles ur ON r.id = ur.role_id \
         WHERE ur.user_id = $1 ORDER BY r.name",
    )
    .bind(user_id)
    .fetch_all(&app.db)
    .await
    .expect("read roles")
}

/// The body that saves a user edit form, its `fields` (from [`csrf_token`])
/// first, with the given role ids ticked.
fn edit_body(fields: &str, name: &str, mail: &str, role_ids: &[Uuid]) -> String {
    let mut body = format!(
        "{fields}&name={name}&mail={}&status=1",
        mail.replace('@', "%40")
    );
    for id in role_ids {
        body.push_str(&format!("&role_{id}=1"));
    }
    body
}

/// A delegated user administrator: a non-superuser whose one role grants
/// `administer users` plus `extra`, logged in.
///
/// Returns the session cookies, the username and the user id. The role and the
/// user are both named `{prefix}_{tag}`.
async fn login_delegate(
    app: &TestApp,
    prefix: &str,
    tag: &str,
    extra: &[&str],
) -> (String, String, Uuid) {
    let role = Role::create(&app.db, &format!("{prefix}_{tag}"))
        .await
        .expect("create role");
    common::track_test_role(&app.db, role.id);
    for permission in std::iter::once(&"administer users").chain(extra) {
        Role::add_permission(&app.db, role.id, permission)
            .await
            .expect("grant");
    }

    let name = format!("{prefix}_{tag}");
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = user_id_of(app, &name).await;
    Role::assign_to_user(&app.db, id, role.id)
        .await
        .expect("assign");
    app.state.permissions().invalidate_user(id);
    let cookies = app.login(&name, "test-password-123").await;

    (cookies, name, id)
}

/// An administrator, a target user, and a role holding nothing special.
async fn fixture(app: &TestApp) -> (String, String, Uuid, Role, String) {
    let tag = Uuid::now_v7().simple().to_string();

    let admin = format!("rolesadmin_{tag}");
    let cookies = app
        .create_and_login_admin(&admin, "test-password-123", &format!("{admin}@example.com"))
        .await;

    let target = format!("rolestarget_{tag}");
    app.create_test_user(
        &target,
        "test-password-123",
        &format!("{target}@example.com"),
    )
    .await;
    let target_id = user_id_of(app, &target).await;

    let role = Role::create(&app.db, &format!("network_admin_{tag}"))
        .await
        .expect("create role");
    common::track_test_role(&app.db, role.id);

    (cookies, target, target_id, role, tag)
}

/// The form offers the roles, with the ones already held ticked.
#[test]
fn the_user_edit_form_offers_role_checkboxes() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, _target, target_id, role, _tag) = fixture(app).await;

        let (status, html) = get(
            app,
            &cookies,
            &format!("/admin/people/{target_id}/edit"),
            "roleform",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(&format!(r#"name="role_{}""#, role.id)),
            "the role must be on the form, got: {html}"
        );
        assert!(html.contains(&role.name), "and named");
    });
}

/// The headline case: the form puts a user in a role.
#[test]
fn the_user_edit_form_assigns_a_role() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, target, target_id, role, _tag) = fixture(app).await;
        let path = format!("/admin/people/{target_id}/edit");

        assert!(
            roles_of(app, target_id).await.is_empty(),
            "the target starts with no roles"
        );

        let token = csrf_token(app, &cookies, &path, "roleassign").await;
        let status = post(
            app,
            &cookies,
            &path,
            edit_body(
                &token,
                &target,
                &format!("{target}@example.com"),
                &[role.id],
            ),
            "roleassign",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);

        assert_eq!(
            roles_of(app, target_id).await,
            vec![role.name.clone()],
            "the role must have been assigned"
        );
    });
}

/// And takes it away again when the box is unticked.
#[test]
fn the_user_edit_form_removes_a_role() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, target, target_id, role, _tag) = fixture(app).await;
        let path = format!("/admin/people/{target_id}/edit");

        Role::assign_to_user(&app.db, target_id, role.id)
            .await
            .expect("seed membership");
        assert_eq!(roles_of(app, target_id).await, vec![role.name.clone()]);

        let token = csrf_token(app, &cookies, &path, "roleremove").await;
        let status = post(
            app,
            &cookies,
            &path,
            edit_body(&token, &target, &format!("{target}@example.com"), &[]),
            "roleremove",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);

        assert!(
            roles_of(app, target_id).await.is_empty(),
            "the role must have been removed"
        );
    });
}

/// A user without `administer users` cannot change anyone's roles.
#[test]
fn a_user_without_the_permission_cannot_assign_a_role() {
    run_test(async {
        let app = shared_app().await;
        let (admin_cookies, target, target_id, role, tag) = fixture(app).await;
        let path = format!("/admin/people/{target_id}/edit");

        // A genuine token, taken by someone who may use the screen, replayed by
        // someone who may not: the permission check is what refuses, not the
        // absence of a token.
        let token = csrf_token(app, &admin_cookies, &path, "rolenoperm-admin").await;

        let outsider = format!("rolesoutsider_{tag}");
        let cookies = app
            .create_and_login_user(
                &outsider,
                "test-password-123",
                &format!("{outsider}@example.com"),
            )
            .await;

        let status = post(
            app,
            &cookies,
            &path,
            edit_body(
                &token,
                &target,
                &format!("{target}@example.com"),
                &[role.id],
            ),
            "rolenoperm",
        )
        .await;

        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(
            roles_of(app, target_id).await.is_empty(),
            "a user without `administer users` must not assign a role"
        );
    });
}

/// Nor their own, which is the case that would be an escalation.
#[test]
fn a_user_without_the_permission_cannot_assign_themselves_a_role() {
    run_test(async {
        let app = shared_app().await;
        let (admin_cookies, _target, _target_id, role, tag) = fixture(app).await;

        let outsider = format!("rolesself_{tag}");
        let cookies = app
            .create_and_login_user(
                &outsider,
                "test-password-123",
                &format!("{outsider}@example.com"),
            )
            .await;
        let own_id = user_id_of(app, &outsider).await;
        let path = format!("/admin/people/{own_id}/edit");

        let token = csrf_token(app, &admin_cookies, &path, "roleself-admin").await;
        let status = post(
            app,
            &cookies,
            &path,
            edit_body(
                &token,
                &outsider,
                &format!("{outsider}@example.com"),
                &[role.id],
            ),
            "roleself",
        )
        .await;

        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(
            roles_of(app, own_id).await.is_empty(),
            "a user must not be able to give themselves a role"
        );
    });
}

/// A delegated user administrator cannot hand out permissions they lack.
///
/// `administer users` is grantable, and roles carry permissions, so without
/// this a delegated user administrator could assign themselves a role holding
/// permissions well beyond their own by way of the screen they were given to
/// manage usernames. Since BL-33 that is an escalation of permissions rather
/// than a promotion to site administrator — `administer site` is an ordinary
/// permission — and it is still an escalation, which is what this guards.
#[test]
fn a_delegated_administrator_cannot_grant_a_role_beyond_their_own_permissions() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();

        // A powerful role the delegate does not hold.
        let powerful = Role::create(&app.db, &format!("powerful_{tag}"))
            .await
            .expect("create role");
        common::track_test_role(&app.db, powerful.id);
        Role::add_permission(&app.db, powerful.id, "administer site")
            .await
            .expect("grant");

        // A delegate: a non-superuser holding only `administer users`.
        let (cookies, delegate, delegate_id) = login_delegate(app, "delegate", &tag, &[]).await;

        let path = format!("/admin/people/{delegate_id}/edit");
        let token = csrf_token(app, &cookies, &path, "roledelegate").await;
        let status = post(
            app,
            &cookies,
            &path,
            edit_body(
                &token,
                &delegate,
                &format!("{delegate}@example.com"),
                &[powerful.id],
            ),
            "roledelegate",
        )
        .await;

        // The save itself succeeds — the delegate may edit users — but the role
        // they may not delegate is not applied.
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(
            !roles_of(app, delegate_id).await.contains(&powerful.name),
            "a delegate must not grant a role carrying permissions they lack, got {:?}",
            roles_of(app, delegate_id).await
        );
    });
}

/// The delegate can still hand out a role wholly within their own permissions.
///
/// The guard above must not make delegation useless.
#[test]
fn a_delegated_administrator_can_grant_a_role_within_their_permissions() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();

        let (cookies, _delegate, _delegate_id) =
            login_delegate(app, "delegate2", &tag, &["access content"]).await;

        // A role holding only something the delegate also holds.
        let modest = Role::create(&app.db, &format!("modest_{tag}"))
            .await
            .expect("create role");
        common::track_test_role(&app.db, modest.id);
        Role::add_permission(&app.db, modest.id, "access content")
            .await
            .expect("grant");

        let target = format!("delegate2target_{tag}");
        app.create_test_user(
            &target,
            "test-password-123",
            &format!("{target}@example.com"),
        )
        .await;
        let target_id = user_id_of(app, &target).await;

        let path = format!("/admin/people/{target_id}/edit");
        let token = csrf_token(app, &cookies, &path, "roledelegate2").await;
        post(
            app,
            &cookies,
            &path,
            edit_body(
                &token,
                &target,
                &format!("{target}@example.com"),
                &[modest.id],
            ),
            "roledelegate2",
        )
        .await;

        assert!(
            roles_of(app, target_id).await.contains(&modest.name),
            "a delegate must still be able to grant what they hold, got {:?}",
            roles_of(app, target_id).await
        );
    });
}

/// The box that keeps the administrator role on the user form: a box left out
/// unticks the role.
async fn administrator_box(app: &TestApp) -> String {
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM roles WHERE is_admin AND tenant_id IS NULL ORDER BY name LIMIT 1",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    format!("role_{id}=1")
}

/// A user who is not an administrator cannot make anyone one through the form.
///
/// The administrator role is one of the form's role boxes, and
/// `administer users` is grantable, so honouring it for a non-administrator
/// would make the permission a self-escalation.
#[test]
fn a_delegated_administrator_cannot_give_the_administrator_role() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();

        let (cookies, delegate, delegate_id) = login_delegate(app, "delegate3", &tag, &[]).await;

        let path = format!("/admin/people/{delegate_id}/edit");
        let token = csrf_token(app, &cookies, &path, "rolesuper").await;
        post(
            app,
            &cookies,
            &path,
            format!(
                "{token}&name={delegate}&mail={delegate}%40example.com&status=1&{}",
                administrator_box(app).await
            ),
            "rolesuper",
        )
        .await;

        let is_admin: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id \
             WHERE ur.user_id = $1 AND r.is_admin)",
        )
        .bind(delegate_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(
            !is_admin,
            "a non-administrator must not be able to make themselves one"
        );
    });
}

/// The CLI path, exercised at the layer the CLI calls.
///
/// `run_user_command` builds its own pool from the environment and is private to
/// the binary, so the test drives the same model calls its arms do:
/// `find_by_name`, `get_user_roles`, `assign_to_user`, `remove_from_user`. What
/// this pins is that the data layer the verbs sit on behaves, including the
/// idempotence the `role-add` arm reports on.
#[test]
fn the_cli_role_verbs_assign_and_remove_by_name() {
    run_test(async {
        let app = shared_app().await;
        let (_cookies, target, target_id, role, _tag) = fixture(app).await;

        // `user role-add <name> <role>`: both looked up by name.
        let user = trovato_kernel::models::User::find_by_name(&app.db, &target)
            .await
            .expect("query")
            .expect("the user must be found by name");
        let found = Role::find_by_name(&app.db, &role.name)
            .await
            .expect("query")
            .expect("the role must be found by name");

        Role::assign_to_user(&app.db, user.id, found.id)
            .await
            .expect("assign");
        assert_eq!(roles_of(app, target_id).await, vec![role.name.clone()]);

        // Re-running is not an error; the arm reports "already had".
        Role::assign_to_user(&app.db, user.id, found.id)
            .await
            .expect("assigning twice must not fail");
        assert_eq!(
            roles_of(app, target_id).await,
            vec![role.name.clone()],
            "and must not duplicate the membership"
        );

        // `user role-remove <name> <role>`.
        Role::remove_from_user(&app.db, user.id, found.id)
            .await
            .expect("remove");
        assert!(roles_of(app, target_id).await.is_empty());
    });
}

// =============================================================================
// Acting on an account: the delegation rule applied to people
// =============================================================================
//
// The role checkboxes above only let a delegate hand out what they hold. The
// same rule applies to the account itself: a delegate may edit, reset, block or
// delete only someone whose permissions are all among their own, and never a
// superuser. Without it, `administer users` reaches every account on the site,
// superusers included, through the password and email fields.

async fn stored_pass(app: &TestApp, user_id: Uuid) -> String {
    sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&app.db)
        .await
        .expect("read pass")
}

async fn stored_mail(app: &TestApp, user_id: Uuid) -> String {
    sqlx::query_scalar("SELECT mail FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&app.db)
        .await
        .expect("read mail")
}

async fn stored_status(app: &TestApp, user_id: Uuid) -> i16 {
    sqlx::query_scalar("SELECT status FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&app.db)
        .await
        .expect("read status")
}

async fn exists(app: &TestApp, user_id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&app.db)
        .await
        .expect("count")
        == 1
}

/// A user form for a delegate, read from their own edit page rather than from
/// the target's: the target's form is exactly what a refused delegate may not
/// open, and a real form posted to the target must still be refused.
async fn listing_token(app: &TestApp, cookies: &str, own_id: Uuid, bucket: &str) -> String {
    csrf_token(
        app,
        cookies,
        &format!("/admin/people/{own_id}/edit"),
        bucket,
    )
    .await
}

/// A superuser, created directly, with their id.
async fn superuser(app: &TestApp, prefix: &str, tag: &str) -> (String, Uuid) {
    let name = format!("{prefix}_{tag}");
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = user_id_of(app, &name).await;
    (name, id)
}

/// A delegate cannot reset a superuser's password.
#[test]
fn a_delegate_cannot_change_a_superusers_password() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let (cookies, _delegate, own_id) = login_delegate(app, "dlgpass", &tag, &[]).await;
        let (target, target_id) = superuser(app, "dlgpasssu", &tag).await;
        let before = stored_pass(app, target_id).await;

        let token = listing_token(app, &cookies, own_id, "dlgpass").await;
        let status = post(
            app,
            &cookies,
            &format!("/admin/people/{target_id}/edit"),
            format!(
                "{}&{}&password=taken-over-password-1",
                edit_body(&token, &target, &format!("{target}@example.com"), &[]),
                administrator_box(app).await
            ),
            "dlgpass",
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN, "the edit must be refused");
        assert_eq!(
            stored_pass(app, target_id).await,
            before,
            "a delegate must not change a superuser's password"
        );
        app.login(&target, "test-password-123").await;
    });
}

/// Nor their email, which is a password reset by another route.
#[test]
fn a_delegate_cannot_change_a_superusers_mail() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let (cookies, _delegate, own_id) = login_delegate(app, "dlgmail", &tag, &[]).await;
        let (target, target_id) = superuser(app, "dlgmailsu", &tag).await;

        let token = listing_token(app, &cookies, own_id, "dlgmail").await;
        let status = post(
            app,
            &cookies,
            &format!("/admin/people/{target_id}/edit"),
            format!(
                "{}&{}",
                edit_body(&token, &target, &format!("taken_{tag}@example.com"), &[]),
                administrator_box(app).await
            ),
            "dlgmail",
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            stored_mail(app, target_id).await,
            format!("{target}@example.com"),
            "a delegate must not change a superuser's email"
        );
    });
}

/// Nor block them.
#[test]
fn a_delegate_cannot_block_a_superuser() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let (cookies, _delegate, own_id) = login_delegate(app, "dlgblock", &tag, &[]).await;
        let (target, target_id) = superuser(app, "dlgblocksu", &tag).await;

        let token = listing_token(app, &cookies, own_id, "dlgblock").await;
        let body = edit_body(&token, &target, &format!("{target}@example.com"), &[])
            .replace("&status=1", "")
            + "&"
            + &administrator_box(app).await;
        let status = post(
            app,
            &cookies,
            &format!("/admin/people/{target_id}/edit"),
            body,
            "dlgblock",
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            stored_status(app, target_id).await,
            1,
            "a delegate must not block a superuser"
        );
    });
}

/// Nor delete them.
#[test]
fn a_delegate_cannot_delete_a_superuser() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let (cookies, _delegate, _id) = login_delegate(app, "dlgdel", &tag, &[]).await;
        let (_target, target_id) = superuser(app, "dlgdelsu", &tag).await;

        // A real delete form, for an ordinary account the delegate may delete,
        // posted to the superuser.
        let other = format!("dlgdelother_{tag}");
        app.create_test_user(&other, "test-password-123", &format!("{other}@example.com"))
            .await;
        let other_id = user_id_of(app, &other).await;
        let token = csrf_token(
            app,
            &cookies,
            &format!("/admin/people/{other_id}/delete"),
            "dlgdel",
        )
        .await;
        let status = post(
            app,
            &cookies,
            &format!("/admin/people/{target_id}/delete"),
            token,
            "dlgdel",
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            exists(app, target_id).await,
            "a delegate must not delete a superuser"
        );
    });
}

/// The rule is about permissions, not only the superuser flag: a delegate
/// cannot reset the password of someone who holds a permission they lack.
#[test]
fn a_delegate_cannot_reset_the_password_of_someone_holding_more_than_they_do() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let (cookies, _delegate, own_id) = login_delegate(app, "dlgmore", &tag, &[]).await;

        let site_role = Role::create(&app.db, &format!("dlgmoresite_{tag}"))
            .await
            .expect("create role");
        common::track_test_role(&app.db, site_role.id);
        Role::add_permission(&app.db, site_role.id, "administer site")
            .await
            .expect("grant");
        let target = format!("dlgmoretarget_{tag}");
        app.create_test_user(
            &target,
            "test-password-123",
            &format!("{target}@example.com"),
        )
        .await;
        let target_id = user_id_of(app, &target).await;
        Role::assign_to_user(&app.db, target_id, site_role.id)
            .await
            .expect("assign");
        app.state.permissions().invalidate_user(target_id);
        let before = stored_pass(app, target_id).await;

        let token = listing_token(app, &cookies, own_id, "dlgmore").await;
        let status = post(
            app,
            &cookies,
            &format!("/admin/people/{target_id}/edit"),
            format!(
                "{}&password=taken-over-password-1",
                edit_body(
                    &token,
                    &target,
                    &format!("{target}@example.com"),
                    &[site_role.id]
                )
            ),
            "dlgmore",
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            stored_pass(app, target_id).await,
            before,
            "a delegate must not reset the password of someone holding `administer site`"
        );
    });
}

/// The guard must not make delegation useless: a delegate still manages an
/// ordinary account in full.
#[test]
fn a_delegate_can_still_manage_an_ordinary_user() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let (cookies, _delegate, _id) = login_delegate(app, "dlgok", &tag, &[]).await;

        let target = format!("dlgoktarget_{tag}");
        app.create_test_user(
            &target,
            "test-password-123",
            &format!("{target}@example.com"),
        )
        .await;
        let target_id = user_id_of(app, &target).await;
        let path = format!("/admin/people/{target_id}/edit");
        let before = stored_pass(app, target_id).await;

        // Edit, with a password reset, through the form the delegate may open.
        let token = csrf_token(app, &cookies, &path, "dlgok").await;
        let status = post(
            app,
            &cookies,
            &path,
            format!(
                "{}&password=a-new-password-123",
                edit_body(&token, &target, &format!("new_{tag}@example.com"), &[])
            ),
            "dlgok",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            stored_mail(app, target_id).await,
            format!("new_{tag}@example.com")
        );
        assert_ne!(stored_pass(app, target_id).await, before, "password reset");

        // Block.
        let token = csrf_token(app, &cookies, &path, "dlgok").await;
        let body = edit_body(&token, &target, &format!("new_{tag}@example.com"), &[])
            .replace("&status=1", "");
        let status = post(app, &cookies, &path, body, "dlgok").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(stored_status(app, target_id).await, 0, "blocked");

        // Delete.
        let delete = format!("/admin/people/{target_id}/delete");
        let token = csrf_token(app, &cookies, &delete, "dlgok").await;
        let status = post(app, &cookies, &delete, token, "dlgok").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(!exists(app, target_id).await, "deleted");
    });
}

/// A superuser keeps every power over another superuser.
#[test]
fn a_superuser_can_still_edit_and_delete_another_superuser() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let actor = format!("suactor_{tag}");
        let cookies = app
            .create_and_login_admin(&actor, "test-password-123", &format!("{actor}@example.com"))
            .await;
        let (target, target_id) = superuser(app, "sutarget", &tag).await;
        let path = format!("/admin/people/{target_id}/edit");
        let before = stored_pass(app, target_id).await;

        let token = csrf_token(app, &cookies, &path, "suactor").await;
        let status = post(
            app,
            &cookies,
            &path,
            format!(
                "{}&{}&password=a-new-password-123",
                edit_body(&token, &target, &format!("su_new_{tag}@example.com"), &[]),
                administrator_box(app).await
            ),
            "suactor",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            stored_mail(app, target_id).await,
            format!("su_new_{tag}@example.com")
        );
        assert_ne!(stored_pass(app, target_id).await, before);

        let delete = format!("/admin/people/{target_id}/delete");
        let token = csrf_token(app, &cookies, &delete, "suactor").await;
        let status = post(app, &cookies, &delete, token, "suactor").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(!exists(app, target_id).await);
    });
}

/// A role's permissions come back in one order whatever plan Postgres picks
/// for the read. B575b: `get_permissions` had no order, so a sequential scan
/// gave the order the rows were written in and an index scan the key's order,
/// and the plan changes with the table's statistics: the tenant isolation
/// test saw a site's author grants "change" between two reads of the same
/// rows. Forced here by turning one plan off and then the other.
#[test]
fn a_roles_permissions_read_the_same_under_any_plan() {
    run_test(async {
        let app = shared_app().await;
        let role = Role::create(&app.db, &format!("b575b-order-{}", Uuid::now_v7().simple()))
            .await
            .unwrap();
        common::track_test_role(&app.db, role.id);
        // Written in an order that is not the key's.
        for permission in ["search content", "access content", "post comments"] {
            Role::add_permission(&app.db, role.id, permission)
                .await
                .unwrap();
        }
        let mut reads = Vec::new();
        for settings in [
            "SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; \
             SET LOCAL enable_indexonlyscan = off",
            "SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off",
        ] {
            let mut tx = app.db.begin().await.unwrap();
            sqlx::raw_sql(settings).execute(&mut *tx).await.unwrap();
            reads.push(Role::get_permissions(&mut *tx, role.id).await.unwrap());
            tx.rollback().await.unwrap();
        }
        let sorted = ["access content", "post comments", "search content"];
        assert_eq!(reads[0], sorted, "sorted under a sequential scan");
        assert_eq!(reads[1], sorted, "sorted under an index scan");
    });
}
