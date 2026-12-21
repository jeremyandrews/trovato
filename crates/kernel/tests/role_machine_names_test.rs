#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG96: a role has a machine name that never changes and a label people read.
//!
//! Renaming a role, a built in one included, must change only what a person
//! reads. Every grant, group mapping, upload limit and AI budget refers to the
//! role by its machine name, so none of them may notice a rename.
//!
//! Every fixture is owned by the test that makes it and removed when it ends.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, hold_across_processes, run_test, shared_app, test_ip_for};
use trovato_kernel::access::decide::{ViewerFacts, holds_site_role};
use trovato_kernel::models::role::well_known::{ANONYMOUS_ROLE_ID, AUTHENTICATED_ROLE_ID};
use trovato_kernel::models::{Role, SiteConfig, User};
use trovato_kernel::services::ai_token_budget::{BudgetAction, BudgetConfig, BudgetPeriod};
use uuid::Uuid;

const PROVIDER: &str = "bg96-provider";

async fn machine_name_of(app: &TestApp, id: Uuid) -> String {
    sqlx::query_scalar("SELECT machine_name FROM roles WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .expect("a role has a machine name")
}

/// A signed in user with no role of their own besides `role`.
async fn user_with(app: &TestApp, role: Uuid) -> User {
    let name = common::username("bg96");
    app.create_test_user(
        &name,
        "Machine-Name-Pass-1",
        &format!("{name}@example.test"),
    )
    .await;
    let user = User::find_by_name(&app.db, &name).await.unwrap().unwrap();
    Role::assign_to_user(&app.db, user.id, role).await.unwrap();
    user
}

fn viewer(user: &User, site_roles: Vec<String>) -> ViewerFacts {
    ViewerFacts {
        id: user.id,
        authenticated: true,
        admin: false,
        background: false,
        permissions: vec![],
        site_roles,
    }
}

/// Restore the site wide key `key` when the test ends.
async fn restore_site_config(app: &TestApp, key: &'static str) {
    let previous = SiteConfig::get(&app.db, key).await.unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        match previous {
            Some(v) => SiteConfig::set(&db, key, v).await.unwrap(),
            None => {
                SiteConfig::delete(&db, key).await.unwrap();
            }
        }
    });
}

#[test]
fn renaming_a_role_keeps_its_limits_budget_mapping_and_grants() {
    run_test(async {
        let app = shared_app().await;
        hold_across_processes(&app.db, "bg96:upload_limits").await;
        hold_across_processes(&app.db, "bg96:ai_token_budgets").await;
        restore_site_config(app, "upload_limits").await;
        restore_site_config(app, "ai_token_budgets").await;

        let label = format!("BG96 Editors {}", Uuid::now_v7().simple());
        let role = Role::create(&app.db, &label).await.unwrap();
        common::track_test_role(&app.db, role.id);
        let machine = machine_name_of(app, role.id).await;
        assert_ne!(machine, label, "the machine name is not the label");
        assert!(
            machine
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "{machine}"
        );
        Role::add_permission(&app.db, role.id, "edit any content")
            .await
            .unwrap();
        let user = user_with(app, role.id).await;

        // An upload limit and an AI budget, both set under the machine name.
        SiteConfig::set(
            &app.db,
            "upload_limits",
            serde_json::json!({"default": 1, "roles": { machine.clone(): 3000 }}),
        )
        .await
        .unwrap();
        let mut config = BudgetConfig {
            period: BudgetPeriod::Monthly,
            action_on_limit: BudgetAction::Deny,
            ..BudgetConfig::default()
        };
        config.defaults.insert(
            PROVIDER.to_string(),
            [(machine.clone(), 777u64)].into_iter().collect(),
        );
        app.state.ai_budgets().save_config(&config).await.unwrap();

        let observe = || async {
            let names = app
                .state
                .permissions()
                .user_role_names(user.id)
                .await
                .unwrap();
            let permissions = app
                .state
                .permissions()
                .user_permissions(&user)
                .await
                .unwrap();
            let limit = app.state.files().upload_limit(user.id, "text/plain").await;
            let budget = app
                .state
                .ai_budgets()
                .check_budget(&app.db, user.id, PROVIDER)
                .await
                .unwrap()
                .limit;
            // A group role mapped from the machine name.
            let held = holds_site_role(&viewer(&user, names.to_vec()), &machine);
            (names.to_vec(), permissions, limit, budget, held)
        };

        let before = observe().await;
        assert!(before.0.contains(&machine), "{:?}", before.0);
        assert!(before.1.contains("edit any content"));
        assert_eq!(before.2, 3000, "the upload limit applies");
        assert_eq!(before.3, 777, "the budget applies");
        assert!(before.4, "the group mapping holds");

        let renamed = format!("Renamed {}", Uuid::now_v7().simple());
        app.state
            .roles()
            .update(role.id, &renamed)
            .await
            .unwrap()
            .expect("the role exists");

        assert_eq!(
            observe().await,
            before,
            "a rename changes nothing but the label"
        );
        assert_eq!(machine_name_of(app, role.id).await, machine);
        let stored: String = sqlx::query_scalar("SELECT name FROM roles WHERE id = $1")
            .bind(role.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, renamed, "the label did change");
    });
}

#[test]
fn renaming_the_authenticated_role_keeps_every_signed_in_users_permissions() {
    run_test(async {
        let app = shared_app().await;
        hold_across_processes(&app.db, "bg96:builtin_labels").await;
        let original: String = sqlx::query_scalar("SELECT name FROM roles WHERE id = $1")
            .bind(AUTHENTICATED_ROLE_ID)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let db = app.db.clone();
        let state = app.state.clone();
        defer_cleanup(move || async move {
            state
                .roles()
                .update(AUTHENTICATED_ROLE_ID, &original)
                .await
                .unwrap();
            drop(db);
        });

        let plain =
            common::create_test_role(app, &format!("bg96_plain_{}", Uuid::now_v7().simple())).await;
        let user = user_with(app, plain).await;
        let before = app
            .state
            .permissions()
            .user_permissions(&user)
            .await
            .unwrap();
        let names_before = app
            .state
            .permissions()
            .user_role_names(user.id)
            .await
            .unwrap();
        assert!(names_before.iter().any(|n| n == "authenticated"));
        assert!(before.contains("view own profile"), "{before:?}");

        app.state
            .roles()
            .update(AUTHENTICATED_ROLE_ID, "Everyone signed in")
            .await
            .unwrap();

        let after = app
            .state
            .permissions()
            .user_permissions(&user)
            .await
            .unwrap();
        let names_after = app
            .state
            .permissions()
            .user_role_names(user.id)
            .await
            .unwrap();
        assert_eq!(before, after);
        assert_eq!(*names_before, *names_after);
        assert!(holds_site_role(&viewer(&user, vec![]), "authenticated"));
        assert_eq!(
            machine_name_of(app, AUTHENTICATED_ROLE_ID).await,
            "authenticated"
        );
        assert_eq!(machine_name_of(app, ANONYMOUS_ROLE_ID).await, "anonymous");
    });
}

#[test]
fn a_machine_name_cannot_be_changed() {
    run_test(async {
        let app = shared_app().await;
        let id =
            common::create_test_role(app, &format!("bg96_fixed_{}", Uuid::now_v7().simple())).await;
        let machine = machine_name_of(app, id).await;

        // Not by SQL, whatever writes the row.
        let by_sql = sqlx::query("UPDATE roles SET machine_name = 'something_else' WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await;
        assert!(
            by_sql.is_err(),
            "the database refuses a changed machine name"
        );

        // Not through the edit form, which carries the label only.
        let admin = format!("bg96adm_{}", Uuid::now_v7().simple());
        app.create_test_admin(&admin, "test-password-123", &format!("{admin}@example.com"))
            .await;
        let cookies = app.login(&admin, "test-password-123").await;
        let path = format!("/admin/people/roles/{id}/edit");
        let page = get(app, &cookies, &path).await;
        assert!(
            page.contains(&machine),
            "the edit form shows the machine name"
        );
        let form = common::form_in(&page, "role_form").expect("the role form");
        assert!(
            common::input_value_in(form, "machine_name").is_none(),
            "the machine name is not an editable input"
        );
        let token = common::input_value_in(form, "_token").expect("a token");
        let build = common::form_build_id(&page, "role_form");
        let new_label = format!("Edited {}", Uuid::now_v7().simple());
        let response = post(
            app,
            &cookies,
            &path,
            &[
                ("name", &new_label),
                ("machine_name", "forged_name"),
                ("_token", &token),
                ("_form_build_id", &build),
                ("_form_id", "role_form"),
                ("op", "Save changes"),
            ],
        )
        .await;
        assert!(
            response.status() == StatusCode::SEE_OTHER || response.status() == StatusCode::OK,
            "{}",
            response.status()
        );
        assert_eq!(machine_name_of(app, id).await, machine);
        let label: String = sqlx::query_scalar("SELECT name FROM roles WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(label, new_label, "the label saved");
    });
}

#[test]
fn a_new_role_is_refused_a_machine_name_that_is_taken() {
    run_test(async {
        let app = shared_app().await;
        let first =
            common::create_test_role(app, &format!("bg96_dup_{}", Uuid::now_v7().simple())).await;
        let machine = machine_name_of(app, first).await;
        let clash = sqlx::query("INSERT INTO roles (id, name, machine_name) VALUES ($1, $2, $3)")
            .bind(Uuid::now_v7())
            .bind(format!("other label {}", Uuid::now_v7().simple()))
            .bind(&machine)
            .execute(&app.db)
            .await;
        assert!(
            clash.is_err(),
            "machine names are unique among network roles"
        );
    });
}

#[test]
fn the_budget_table_lists_authenticated_once() {
    run_test(async {
        let app = shared_app().await;
        // The limits grid shows once a provider is configured.
        hold_across_processes(&app.db, "bg96:ai_providers").await;
        restore_site_config(app, "ai_providers").await;
        SiteConfig::set(
            &app.db,
            "ai_providers",
            serde_json::json!([{
                "id": PROVIDER,
                "label": "BG96 stub",
                "protocol": "open_ai_compatible",
                "base_url": "http://127.0.0.1:9",
                "api_key_env": "",
                "models": [{"operation": "chat", "model": "stub-model"}],
                "rate_limit_rpm": 0,
                "enabled": true,
            }]),
        )
        .await
        .unwrap();
        let admin = format!("bg96bud_{}", Uuid::now_v7().simple());
        app.create_test_admin(&admin, "test-password-123", &format!("{admin}@example.com"))
            .await;
        let cookies = app.login(&admin, "test-password-123").await;
        let page = get(app, &cookies, "/admin/system/ai-budgets").await;
        // One limit field per role and provider, named for the role's machine
        // name: a single authenticated field, where the page used to carry one
        // for the role's label and a second for an invented "authenticated".
        let prefix = format!("name=\"limit_{PROVIDER}_");
        let fields: Vec<&str> = page
            .match_indices(&prefix)
            .map(|(at, _)| {
                let rest = &page[at + prefix.len()..];
                &rest[..rest.find('"').unwrap_or(rest.len())]
            })
            .filter(|role| role.starts_with("authenticated"))
            .collect();
        assert_eq!(
            fields,
            ["authenticated"],
            "one authenticated column, keyed by the machine name"
        );
    });
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", test_ip_for("bg96"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn post(
    app: &TestApp,
    cookies: &str,
    path: &str,
    fields: &[(&str, &str)],
) -> axum::response::Response {
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", urlenc(k), urlenc(v)))
        .collect::<Vec<_>>()
        .join("&");
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for("bg96"))
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

fn urlenc(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
