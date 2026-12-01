#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The admin lists' filters and order (B157b: K-admin-content-list,
//! K-admin-list-pager).
//!
//! - The people list filters by role and by status and shows each account's
//!   roles, as Drupal's does. It filtered by name or email only.
//! - The alias list is in alias order by default, so a page is where it reads;
//!   it was newest first, which hid an old alias on a later page.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app, test_ip_for};
use uuid::Uuid;

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn admin(app: &TestApp, prefix: &str) -> String {
    let name = common::username(prefix);
    app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await
}

/// One role held by one of two accounts sharing a unique name stem; the role
/// filter keeps its holder, the roles column names it, and the status filter
/// keeps a blocked account out of the active list.
#[test]
fn the_people_list_filters_by_role_and_status_and_names_the_roles() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "b157b_people").await;
        let stem = format!("b157bp{}", &Uuid::now_v7().simple().to_string()[22..]);

        let (holder, _) = common::user_holding(app, &format!("{stem}_editor"), &[]).await;
        let (blocked, _) = common::user_holding(app, &format!("{stem}_blocked"), &[]).await;
        let role_name = format!("{stem} role");
        let role = trovato_kernel::models::Role::create(&app.db, &role_name)
            .await
            .unwrap();
        let pool = app.db.clone();
        let role_id = role.id;
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM roles WHERE id = $1")
                .bind(role_id)
                .execute(&pool)
                .await;
        });
        trovato_kernel::models::Role::assign_to_user(&app.db, holder, role.id)
            .await
            .unwrap();
        sqlx::query("UPDATE users SET status = 0 WHERE id = $1")
            .bind(blocked)
            .execute(&app.db)
            .await
            .unwrap();

        let (status, html) = get(app, &cookies, &format!("/admin/people?q={stem}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(r#"name="role""#), "the role filter");
        assert!(html.contains(r#"name="status""#), "the status filter");
        assert!(html.contains(&role_name), "the roles column names the role");
        assert!(html.contains(&format!("{stem}_editor")));
        assert!(html.contains(&format!("{stem}_blocked")));

        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/people?q={stem}&role={}", role.id),
        )
        .await;
        assert!(html.contains(&format!("{stem}_editor")), "the holder");
        assert!(!html.contains(&format!("{stem}_blocked")), "not the other");

        let (_, html) = get(app, &cookies, &format!("/admin/people?q={stem}&status=1")).await;
        assert!(html.contains(&format!("{stem}_editor")));
        assert!(!html.contains(&format!("{stem}_blocked")), "blocked is out");
        let (_, html) = get(app, &cookies, &format!("/admin/people?q={stem}&status=0")).await;
        assert!(html.contains(&format!("{stem}_blocked")));
        assert!(!html.contains(&format!("{stem}_editor")));
    });
}

/// The alias list is in alias order unless asked otherwise.
#[test]
fn the_alias_list_is_in_alias_order() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "b157b_alias_order").await;
        let stem = format!("b157ba{}", &Uuid::now_v7().simple().to_string()[22..]);
        // Written newest last, read alphabetically.
        let mut ids = Vec::new();
        for name in ["zulu", "alpha", "mike"] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
                 VALUES ($1, $2, $3, 'en', $4, $5)",
            )
            .bind(id)
            .bind(format!("/b157b-source/{name}"))
            .bind(format!("/{stem}-{name}"))
            .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
            .bind(chrono::Utc::now().timestamp() + ids.len() as i64)
            .execute(&app.db)
            .await
            .expect("seed an alias");
            ids.push(id);
        }
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE id = ANY($1)")
                .bind(&ids)
                .execute(&pool)
                .await;
        });

        let (status, html) =
            get(app, &cookies, &format!("/admin/structure/aliases?q={stem}")).await;
        assert_eq!(status, StatusCode::OK);
        let at = |name: &str| html.find(&format!("{stem}-{name}")).expect(name);
        assert!(
            at("alpha") < at("mike") && at("mike") < at("zulu"),
            "alias order"
        );
    });
}
