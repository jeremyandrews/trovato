#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Field access tab of a content type (B531): the table, its save through
//! the form pipeline, and what a save stores. The rules themselves are in
//! `field_access_rules_test.rs`.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::models::{ItemType, Role};
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::new()))
            .join()
            .expect("app init thread panicked")
    })
}

struct Screen {
    admin: String,
    admin_id: Uuid,
    type_name: String,
    path: String,
    crew: Uuid,
}

impl Screen {
    async fn new(app: &'static TestApp) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let type_name = format!("b531s_{sfx}");
        let t = type_name.clone();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = ItemType::delete(&db, &t).await;
        });
        let fields: Vec<_> = ["note", "budget"]
            .iter()
            .map(|n| {
                trovato_sdk::types::FieldDefinition::new(
                    n,
                    trovato_sdk::types::FieldType::Text { max_length: None },
                )
                .label(n)
            })
            .collect();
        app.state
            .content_types()
            .create(
                &type_name,
                "Screen type",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .expect("create type");
        let crew = Role::create(&app.db, &format!("crew{sfx}")).await.unwrap();
        common::track_test_role(&app.db, crew.id);
        let name = common::username("b531admin");
        let admin = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let admin_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("the admin just made");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            // The save is the tool `field_access_set`: its audit rows are this
            // admin's, and go with it.
            sqlx::query(
                "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE name = $1)",
            )
            .bind(&name)
            .execute(&db)
            .await
            .ok();
            sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&name)
                .execute(&db)
                .await
                .ok();
        });
        Self {
            admin,
            admin_id,
            path: format!("/admin/structure/types/{type_name}/access"),
            type_name,
            crew: crew.id,
        }
    }

    async fn page(&self, app: &TestApp) -> String {
        self.page_as(app, &self.admin).await
    }

    async fn page_as(&self, app: &TestApp, cookies: &str) -> String {
        let response = app
            .request_with_cookies(
                Request::get(&self.path).body(Body::empty()).unwrap(),
                cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        String::from_utf8_lossy(&body).replace("&#x2F;", "/")
    }

    /// Save with exactly `ticked` boxes ticked.
    async fn save(&self, app: &TestApp, ticked: &[String]) -> (StatusCode, String) {
        self.save_as(app, &self.admin, ticked).await
    }

    /// Save as the holder of `cookies` with exactly `ticked` boxes ticked.
    async fn save_as(
        &self,
        app: &TestApp,
        cookies: &str,
        ticked: &[String],
    ) -> (StatusCode, String) {
        let html = self.page_as(app, cookies).await;
        let mut body = format!(
            "_token={}&_form_build_id={}",
            urlencoding::encode(&common::input_value_in(&html, "_token").unwrap()),
            urlencoding::encode(&common::form_build_id(&html, "field_access_form")),
        );
        for name in ticked {
            body.push_str(&format!("&{name}=1"));
        }
        let response = app
            .request_with_cookies(
                Request::post(&self.path)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                cookies,
            )
            .await;
        let status = response.status();
        let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn any(field: &str, op: &str) -> String {
        format!("any__{field}__{op}")
    }

    fn role(&self, field: &str, op: &str) -> String {
        format!("role__{}__{field}__{op}", self.crew)
    }

    async fn access_of(&self, app: &TestApp, field: &str) -> serde_json::Value {
        let settings: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(&self.type_name)
                .fetch_one(&app.db)
                .await
                .unwrap();
        settings["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["field_name"] == field)
            .unwrap()["settings"]["access"]
            .clone()
    }

    async fn granted(&self, app: &TestApp, op: &str, field: &str) -> bool {
        let name = trovato_kernel::content::field_limits::permission(op, &self.type_name, field);
        Role::get_permissions(&app.db, self.crew)
            .await
            .unwrap()
            .contains(&name)
    }
}

#[test]
fn the_page_is_a_captioned_table_through_the_form_pipeline() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        let html = s.page(app).await;
        assert!(html.contains("data-form-pipeline"));
        assert!(html.contains("<caption"));
        assert!(html.contains("Who can see and change each field of Screen type"));
        assert!(html.contains(r#"scope="col""#) && html.contains(r#"scope="row""#));
        assert!(html.contains("Anyone who can see the item"));
        assert!(html.contains("What this changes:"));
    });
}

#[test]
fn saving_limits_and_grants_stores_the_limit_and_the_role_grant() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        let ticked = vec![
            Screen::any("note", "view"),
            Screen::any("note", "edit"),
            Screen::any("budget", "view"),
            s.role("budget", "edit"),
        ];
        let (status, body) = s.save(app, &ticked).await;
        assert!(status.is_redirection(), "{status}: {body}");
        assert_eq!(
            s.access_of(app, "budget").await,
            serde_json::json!({ "edit": true })
        );
        assert!(s.access_of(app, "note").await.is_null());
        assert!(s.granted(app, "edit", "budget").await);
        assert!(!s.granted(app, "view", "budget").await);

        // The grid lists the permission under "Field access".
        let grid = app
            .request_with_cookies(
                Request::get("/admin/people/permissions")
                    .body(Body::empty())
                    .unwrap(),
                &s.admin,
            )
            .await;
        let grid = String::from_utf8_lossy(&to_bytes(grid.into_body(), 64 << 20).await.unwrap())
            .into_owned();
        assert!(grid.contains(&format!("edit field {} budget", s.type_name)));
        assert!(grid.contains("Field access"));
    });
}

#[test]
fn a_role_ticked_to_change_but_not_to_see_is_refused_with_its_row_error() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        let ticked = vec![
            Screen::any("note", "view"),
            Screen::any("note", "edit"),
            s.role("budget", "edit"),
        ];
        let (status, body) = s.save(app, &ticked).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            body.contains("error-summary")
                && body.contains("but not see it")
                && body.contains("form-item__error"),
            "{body}"
        );
        assert!(
            s.access_of(app, "budget").await.is_null(),
            "a refused save stores nothing"
        );
        assert!(!s.granted(app, "edit", "budget").await);
    });
}

#[test]
fn anyone_ticked_with_roles_ticked_saves_as_open() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        let ticked = vec![
            Screen::any("note", "view"),
            Screen::any("note", "edit"),
            Screen::any("budget", "view"),
            Screen::any("budget", "edit"),
            s.role("budget", "view"),
        ];
        let (status, body) = s.save(app, &ticked).await;
        assert!(status.is_redirection(), "{status}: {body}");
        assert!(s.access_of(app, "budget").await.is_null());
    });
}

#[test]
fn open_change_on_a_field_only_some_roles_see_is_refused_at_its_box() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        let ticked = vec![
            Screen::any("note", "view"),
            Screen::any("note", "edit"),
            Screen::any("budget", "edit"),
        ];
        let (status, body) = s.save(app, &ticked).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body.contains("only some roles can see it"), "{body}");
        assert!(
            body.contains(r#"id="any-budget-edit-error""#)
                && body.contains(r#"aria-describedby="any-budget-edit-error""#),
            "the error sits at its box and the box points at it"
        );
        assert!(s.access_of(app, "budget").await.is_null());
    });
}

#[test]
fn revoking_a_deleted_fields_permissions_keeps_the_other_fields_grants() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        let perm =
            |op, field| trovato_kernel::content::field_limits::permission(op, &s.type_name, field);
        for name in [perm("view", "note"), perm("edit", "budget")] {
            Role::add_permission(&app.db, s.crew, &name).await.unwrap();
        }
        app.state
            .roles()
            .revoke_field_permissions(&s.type_name, Some("note"))
            .await
            .unwrap();
        assert!(!s.granted(app, "view", "note").await);
        assert!(s.granted(app, "edit", "budget").await);
    });
}

#[test]
fn the_tool_and_the_screen_store_the_same_rules() {
    run_test(async {
        let app = app();
        let by_screen = Screen::new(app).await;
        let by_tool = Screen::new(app).await;

        // Note open; budget seen and changed by the crew only.
        let ticked = vec![
            Screen::any("note", "view"),
            Screen::any("note", "edit"),
            by_screen.role("budget", "view"),
            by_screen.role("budget", "edit"),
        ];
        let (status, body) = by_screen.save(app, &ticked).await;
        assert!(status.is_redirection(), "{status}: {body}");

        let token = common::tool_token(app, by_tool.admin_id).await;
        let rule = |field: &str, operation: &str, roles: &[Uuid]| {
            serde_json::json!({
                "field": field,
                "operation": operation,
                "anyone": roles.is_empty(),
                "roles": roles,
            })
        };
        let crew = [by_tool.crew];
        let (status, out) = common::call_tool(
            app,
            &token,
            "field_access_set",
            serde_json::json!({
                "content_type": by_tool.type_name,
                "rules": [
                    rule("note", "view", &[]),
                    rule("note", "edit", &[]),
                    rule("budget", "view", &crew),
                    rule("budget", "edit", &crew),
                ],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");

        for field in ["note", "budget"] {
            assert_eq!(
                by_screen.access_of(app, field).await,
                by_tool.access_of(app, field).await,
                "the limit on {field}"
            );
            for op in ["view", "edit"] {
                assert_eq!(
                    by_screen.granted(app, op, field).await,
                    by_tool.granted(app, op, field).await,
                    "the crew's {op} grant on {field}"
                );
            }
        }
        assert!(by_tool.access_of(app, "note").await.is_null());
        assert!(!by_tool.access_of(app, "budget").await.is_null());
        assert!(by_tool.granted(app, "view", "budget").await);
        assert!(by_tool.granted(app, "edit", "budget").await);

        // A rule the screen refuses, the tool refuses too, and stores nothing.
        let (status, out) = common::call_tool(
            app,
            &token,
            "field_access_set",
            serde_json::json!({
                "content_type": by_tool.type_name,
                "rules": [rule("note", "view", &crew), rule("note", "edit", &[])],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert!(by_tool.access_of(app, "note").await.is_null());
        assert!(!by_tool.granted(app, "view", "note").await);
        assert!(!by_tool.granted(app, "edit", "note").await);
        assert!(!by_tool.access_of(app, "budget").await.is_null());
        assert!(by_tool.granted(app, "view", "budget").await);
        assert!(by_tool.granted(app, "edit", "budget").await);
    });
}

#[test]
fn opening_a_limited_field_needs_the_access_a_grant_needs() {
    run_test(async {
        let app = app();
        let s = Screen::new(app).await;
        // Note seen and changed by the crew only; budget open.
        let stored = vec![
            s.role("note", "view"),
            s.role("note", "edit"),
            Screen::any("budget", "view"),
            Screen::any("budget", "edit"),
        ];
        let (status, body) = s.save(app, &stored).await;
        assert!(status.is_redirection(), "{status}: {body}");

        // An editor who runs the site but may not see or change note.
        let sfx = Uuid::now_v7().simple().to_string();
        let editors = Role::create(&app.db, &format!("editors{}", &sfx[sfx.len() - 10..]))
            .await
            .unwrap();
        common::track_test_role(&app.db, editors.id);
        for permission in ["administer site", "access administration pages"] {
            Role::add_permission(&app.db, editors.id, permission)
                .await
                .unwrap();
        }
        let name = common::username("b531editor");
        let db = app.db.clone();
        let n = name.clone();
        defer_cleanup(move || async move {
            sqlx::query(
                "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE name = $1)",
            )
            .bind(&n)
            .execute(&db)
            .await
            .ok();
            sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&n)
                .execute(&db)
                .await
                .ok();
        });
        let editor = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let editor_id = common::user_id_of(app, &name).await;
        Role::assign_to_user(&app.db, editor_id, editors.id)
            .await
            .unwrap();

        // Opening note would show it to everyone who sees the item: refused.
        let opened = vec![
            Screen::any("note", "view"),
            Screen::any("note", "edit"),
            Screen::any("budget", "view"),
            Screen::any("budget", "edit"),
        ];
        let (status, body) = s.save_as(app, &editor, &opened).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains("you do not have that"), "{body}");
        assert!(!s.access_of(app, "note").await.is_null());
        assert!(s.granted(app, "view", "note").await);
        assert!(s.granted(app, "edit", "note").await);

        // Leaving note as it is stored is no grant, and saves.
        let (status, body) = s.save_as(app, &editor, &stored).await;
        assert!(status.is_redirection(), "{status}: {body}");
        assert!(!s.access_of(app, "note").await.is_null());
    });
}
