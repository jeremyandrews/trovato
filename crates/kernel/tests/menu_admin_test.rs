#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Route-level tests for the menu administration screens.
//!
//! Until these routes existed, a site's navigation was editable by exactly one
//! path: hand-writing YAML and running `trovato config import`. `KNOWN-ISSUES.md`
//! and `ROADMAP.md` both said the form belonged before 1.0, because "a site can
//! be configured through the interface" is what 1.0 means here.
//!
//! Everything below goes through a real request against the real router, with a
//! real session and a real CSRF token, because that is where the behaviour under
//! test lives — `require_admin`, `require_csrf`, form decoding and the redirect
//! are all route-layer concerns that a unit test on a helper cannot reach. The
//! tree-shaping and path-validation helpers have their own unit tests beside the
//! code in `routes/admin_menu.rs`.
//!
//! Fixtures are per-test: every menu name and path carries a fresh UUID suffix,
//! so these tests pass under default parallelism and pass again on a database
//! they have already run against.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use uuid::Uuid;

// =============================================================================
// Helpers
// =============================================================================

/// Log in a fresh admin and return the session cookies.
async fn admin_session(app: &TestApp) -> String {
    let name = format!("menuadm_{}", Uuid::now_v7().simple());
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    app.login(&name, "test-password-123").await
}

/// Log in a fresh non-admin and return the session cookies.
async fn plain_session(app: &TestApp) -> String {
    let name = format!("menuusr_{}", Uuid::now_v7().simple());
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    app.login(&name, "test-password-123").await
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// The id of the add and edit form.
const LINK_FORM: &str = "menu_link_form";

/// The id of the form that confirms a link's deletion.
const DELETE_FORM: &str = "menu_link_delete_form";

/// The CSRF token and the build id of the pipeline form `form_id` on a
/// rendered page: what a browser posts back with the form's fields.
fn pipeline_fields(html: &str, form_id: &str) -> (String, String) {
    let form = common::form_in(html, form_id)
        .unwrap_or_else(|| panic!("the page must carry the form {form_id}"));
    let token = common::input_value_in(form, "_token").expect("the form carries a CSRF token");
    (token, common::form_build_id(html, form_id))
}

/// GET a page and return (cookies, body), carrying any refreshed session cookie.
async fn get_page(app: &TestApp, cookies: &str, path: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let refreshed = extract_cookies(&response);
    let cookies = if refreshed.is_empty() {
        cookies.to_string()
    } else {
        refreshed
    };
    let body = body_text(response).await;
    // The body carries the reason on a 500 (a template error is rendered into
    // it), so it belongs in the failure message rather than being discarded.
    assert_eq!(
        status,
        StatusCode::OK,
        "GET {path} should render, got {status}: {body}"
    );
    (cookies, body)
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// POST a form-urlencoded body.
async fn post_form(
    app: &TestApp,
    cookies: &str,
    path: &str,
    fields: &[(&str, &str)],
) -> axum::response::Response {
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// Create a link through the form and return its id, read back from the database.
async fn create_link(
    app: &TestApp,
    cookies: &str,
    menu: &str,
    title: &str,
    path: &str,
    parent: Option<Uuid>,
    weight: i32,
    hidden: bool,
) -> Uuid {
    let (cookies, form) =
        get_page(app, cookies, &format!("/admin/structure/menus/{menu}/add")).await;
    let (token, build) = pipeline_fields(&form, LINK_FORM);
    let parent_field = parent.map(|p| p.to_string()).unwrap_or_default();
    let weight_field = weight.to_string();
    let mut fields = vec![
        ("_token", token.as_str()),
        ("_form_build_id", build.as_str()),
        ("title", title),
        ("path", path),
        ("parent_id", parent_field.as_str()),
        ("weight", weight_field.as_str()),
    ];
    if hidden {
        fields.push(("hidden", "1"));
    }
    let response = post_form(
        app,
        &cookies,
        &format!("/admin/structure/menus/{menu}/add"),
        &fields,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "creating {title} should redirect"
    );

    sqlx::query_scalar(common::menu_links::sql(
        "SELECT id FROM {links} l WHERE menu_name = $1 AND path = $2",
    ))
    .bind(menu)
    .bind(path)
    .fetch_one(&app.db)
    .await
    .expect("the created link must be a row")
}

/// A menu name unique to one test, whose links and record go when the test ends.
fn fresh_menu(app: &TestApp) -> String {
    let menu = format!("m{}", Uuid::now_v7().simple());
    common::defer_menu_cleanup(&app.db, &menu);
    let (db, name) = (app.db.clone(), menu.clone());
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE kind = 7 AND menu_name = $1")
            .bind(name)
            .execute(&db)
            .await
            .expect("remove the links");
    });
    menu
}

// =============================================================================
// Access control
// =============================================================================

/// Every screen requires an admin. A non-admin is refused, not redirected to a
/// login it already has.
#[test]
fn a_non_admin_is_refused_every_menu_screen() {
    run_test(async {
        let app = shared_app().await;
        let cookies = plain_session(app).await;
        let menu = fresh_menu(app);

        for path in [
            "/admin/structure/menus".to_string(),
            format!("/admin/structure/menus/{menu}"),
            format!("/admin/structure/menus/{menu}/add"),
        ] {
            let response = app
                .request_with_cookies(Request::get(&path).body(Body::empty()).unwrap(), &cookies)
                .await;
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{path} must be forbidden to a non-admin"
            );
        }
    });
}

/// An anonymous visitor is refused (a browser is shown the login form)
/// rather than shown the screen.
#[test]
fn an_anonymous_visitor_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let response = app
            .request(
                Request::get("/admin/structure/menus")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    });
}

/// A write without a valid CSRF token is rejected, and writes nothing.
#[test]
fn a_write_without_a_valid_csrf_token_is_rejected() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);
        let path = format!("/csrf-{}", Uuid::now_v7().simple());

        let response = post_form(
            app,
            &cookies,
            &format!("/admin/structure/menus/{menu}/add"),
            &[
                ("_token", "not-a-valid-token"),
                ("title", "Should not exist"),
                ("path", &path),
                ("parent_id", ""),
                ("weight", "0"),
            ],
        )
        .await;

        assert_ne!(
            response.status(),
            StatusCode::SEE_OTHER,
            "a rejected write must not redirect as if it succeeded"
        );

        let landed: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE path = $1",
        ))
        .bind(&path)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(landed, 0, "a CSRF-rejected write must write nothing");
    });
}

// =============================================================================
// Create, edit, reorder
// =============================================================================

/// The create path: a link with a parent, a weight and a hidden flag lands with
/// all four, and the tree lists it nested under its parent.
#[test]
fn a_link_is_created_with_its_parent_weight_and_visibility() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        let root = create_link(
            app,
            &cookies,
            &menu,
            "Docs",
            &format!("/{menu}/docs"),
            None,
            0,
            false,
        )
        .await;
        let child = create_link(
            app,
            &cookies,
            &menu,
            "Guide",
            &format!("/{menu}/docs/guide"),
            Some(root),
            5,
            true,
        )
        .await;

        let (parent_id, weight, hidden, plugin): (Option<Uuid>, i32, bool, String) =
            sqlx::query_as(common::menu_links::sql(
                "SELECT parent_id, weight, hidden, plugin FROM {links} l WHERE id = $1",
            ))
            .bind(child)
            .fetch_one(&app.db)
            .await
            .unwrap();

        assert_eq!(parent_id, Some(root), "the parent select must be applied");
        assert_eq!(weight, 5);
        assert!(hidden, "the hidden checkbox must be applied");
        assert_eq!(plugin, "core", "a link this form creates is core-owned");

        // And the listing renders it as a child rather than a sibling.
        let (_, html) = get_page(app, &cookies, &format!("/admin/structure/menus/{menu}")).await;
        let docs_at = html.find("Docs").expect("the root must be listed");
        let guide_at = html.find("Guide").expect("the child must be listed");
        assert!(
            docs_at < guide_at,
            "the tree must render parent before child"
        );
        assert!(
            html.contains("&#8735;"),
            "a nested row must carry the indent marker"
        );
    });
}

/// Editing a link's parent moves it, including back to the top level.
#[test]
fn editing_a_link_changes_its_parent_in_both_directions() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        let root = create_link(
            app,
            &cookies,
            &menu,
            "Root",
            &format!("/{menu}/root"),
            None,
            0,
            false,
        )
        .await;
        let mover = create_link(
            app,
            &cookies,
            &menu,
            "Mover",
            &format!("/{menu}/mover"),
            None,
            0,
            false,
        )
        .await;

        let edit = format!("/admin/structure/menus/{menu}/{mover}/edit");

        // Top level -> under root.
        let (cookies, form) = get_page(app, &cookies, &edit).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &edit,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Mover"),
                ("path", &format!("/{menu}/mover")),
                ("parent_id", &root.to_string()),
                ("weight", "3"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let parent: Option<Uuid> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT parent_id FROM {links} l WHERE id = $1",
        ))
        .bind(mover)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(parent, Some(root), "the link should have moved under root");

        // Under root -> back to top level, by submitting an empty parent.
        let (cookies, form) = get_page(app, &cookies, &edit).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &edit,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Mover"),
                ("path", &format!("/{menu}/mover")),
                ("parent_id", ""),
                ("weight", "3"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let parent: Option<Uuid> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT parent_id FROM {links} l WHERE id = $1",
        ))
        .bind(mover)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            parent, None,
            "an empty parent field must move the link back to the top level"
        );
    });
}

/// Weight is the reorder mechanism, and the listing reflects it.
#[test]
fn changing_a_weight_reorders_siblings_in_the_listing() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        let first = create_link(
            app,
            &cookies,
            &menu,
            "Alpha",
            &format!("/{menu}/alpha"),
            None,
            0,
            false,
        )
        .await;
        create_link(
            app,
            &cookies,
            &menu,
            "Beta",
            &format!("/{menu}/beta"),
            None,
            5,
            false,
        )
        .await;

        let (cookies, html) =
            get_page(app, &cookies, &format!("/admin/structure/menus/{menu}")).await;
        assert!(
            html.find("Alpha").unwrap() < html.find("Beta").unwrap(),
            "Alpha (weight 0) should sort before Beta (weight 5)"
        );

        // Push Alpha below Beta.
        let edit = format!("/admin/structure/menus/{menu}/{first}/edit");
        let (cookies, form) = get_page(app, &cookies, &edit).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &edit,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Alpha"),
                ("path", &format!("/{menu}/alpha")),
                ("parent_id", ""),
                ("weight", "10"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let (_, html) = get_page(app, &cookies, &format!("/admin/structure/menus/{menu}")).await;
        assert!(
            html.find("Beta").unwrap() < html.find("Alpha").unwrap(),
            "after the reweight, Beta should sort first"
        );
    });
}

// =============================================================================
// Validation
// =============================================================================

/// The add form is a pipeline form: a submission without its build id is
/// refused as expired, and a refused field is marked and explained beside it.
#[test]
fn the_link_form_is_a_pipeline_form_and_marks_the_field_it_refuses() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);
        let add = format!("/admin/structure/menus/{menu}/add");

        let (cookies, form) = get_page(app, &cookies, &add).await;
        assert!(
            common::form_in(&form, LINK_FORM).is_some(),
            "the add form must be built by the pipeline"
        );
        let (token, build) = pipeline_fields(&form, LINK_FORM);

        let response = post_form(
            app,
            &cookies,
            &add,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Off site"),
                ("path", "ftp://example.com/"),
                ("weight", "0"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_text(response).await;
        let form = common::form_in(&html, LINK_FORM).expect("the form is shown again");
        assert!(
            form.contains(r#"id="path-error""#)
                && form.contains(r#"aria-invalid="true""#)
                && form.contains("Path must be a local absolute path"),
            "the refusal must be on the path field, got: {form}"
        );

        // Without its build id a submission is refused as expired. The token
        // is the one the form was shown again with: each is used once.
        let (token, _) = pipeline_fields(&html, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &add,
            &[
                ("_token", &token),
                ("title", "No build id"),
                ("path", &format!("/{menu}/no-build")),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(body_text(response).await.contains("expired"));

        let landed: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE menu_name = $1",
        ))
        .bind(&menu)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(landed, 0, "no refused link may have been written");
    });
}

/// A cycle is refused, and the link keeps the parent it had.
#[test]
fn a_link_cannot_be_made_its_own_descendant() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        let root = create_link(
            app,
            &cookies,
            &menu,
            "Root",
            &format!("/{menu}/root"),
            None,
            0,
            false,
        )
        .await;
        let child = create_link(
            app,
            &cookies,
            &menu,
            "Child",
            &format!("/{menu}/child"),
            Some(root),
            0,
            false,
        )
        .await;
        let grandchild = create_link(
            app,
            &cookies,
            &menu,
            "Grandchild",
            &format!("/{menu}/gc"),
            Some(child),
            0,
            false,
        )
        .await;

        // Try to make the root a child of its own grandchild.
        let edit = format!("/admin/structure/menus/{menu}/{root}/edit");
        let (cookies, form) = get_page(app, &cookies, &edit).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &edit,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Root"),
                ("path", &format!("/{menu}/root")),
                ("parent_id", &grandchild.to_string()),
                ("weight", "0"),
            ],
        )
        .await;

        assert_eq!(
            response.status(),
            StatusCode::OK,
            "a rejected edit re-renders the form rather than redirecting"
        );
        let html = body_text(response).await;
        assert!(
            html.contains("cannot be its own ancestor"),
            "the form must say why, got: {html}"
        );

        let parent: Option<Uuid> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT parent_id FROM {links} l WHERE id = $1",
        ))
        .bind(root)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(parent, None, "the refused edit must not have been applied");
    });
}

/// A stage of the test's own, gone with its links when the test ends.
async fn own_stage(app: &TestApp) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b400f_{}", id.simple());
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', $2, 50, 1, 1)",
    )
    .bind(id)
    .bind(&name)
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, $2, 'internal', false)",
    )
    .bind(id)
    .bind(&name)
    .execute(&app.db)
    .await
    .unwrap();
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE kind = 7 AND stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
    });
    id
}

/// A link written straight to the table, as any writer beside the form may.
async fn raw_link(
    app: &TestApp,
    menu: &str,
    stage: Uuid,
    parent: Option<Uuid>,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    common::menu_links::try_put(
        &app.db,
        &[common::menu_links::Link {
            id,
            parent_id: parent,
            stage_id: stage,
            created: 1,
            changed: 1,
            ..common::menu_links::Link::new(
                trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                menu,
                &format!("/{menu}/{}", id.simple()),
                "b400f",
            )
        }],
    )
    .await
    .map(|()| id)
}

/// The parent stored for a link.
async fn stored_parent(app: &TestApp, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar(common::menu_links::sql(
        "SELECT parent_id FROM {links} l WHERE id = $1",
    ))
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// A Live link goes only under a Live one (B400f): the form refuses a posted
/// parent on a stage, which the select never offers.
#[test]
fn a_parent_on_a_stage_is_refused_by_the_form() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);
        let stage = own_stage(app).await;
        let staged = raw_link(app, &menu, stage, None).await.unwrap();
        let add = format!("/admin/structure/menus/{menu}/add");
        let (cookies, form) = get_page(app, &cookies, &add).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let path = format!("/{menu}/under");
        let response = post_form(
            app,
            &cookies,
            &add,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Under"),
                ("path", &path),
                ("parent_id", &staged.to_string()),
                ("weight", "0"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "the form comes back");
        let html = body_text(response).await;
        assert!(html.contains("Parent must be on Live"), "got: {html}");
        let landed: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE path = $1",
        ))
        .bind(&path)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(landed, 0, "nothing is written");
    });
}

/// Two saves at once, each allowed by what it read, never store a loop
/// between them (B400f): `a` goes under `b` while `b` goes under `a`. Both are
/// under way before either may go on: each waits for the menu, which a third
/// connection holds, so a save that read the parents first would read them now.
#[test]
fn two_saves_at_once_never_store_a_loop() {
    run_test(async {
        let app = shared_app().await;
        let menu = fresh_menu(app);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let a = raw_link(app, &menu, live, None).await.unwrap();
        let b = raw_link(app, &menu, live, None).await.unwrap();
        let under = |link: Uuid, parent: Uuid| {
            trovato_kernel::models::MenuLink::update(
                &app.db,
                link,
                trovato_kernel::models::UpdateMenuLink {
                    menu_name: None,
                    path: None,
                    title: None,
                    parent_id: Some(Some(parent)),
                    weight: None,
                    hidden: None,
                    plugin: None,
                    stage_id: None,
                },
            )
        };
        let mut holder = app.db.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM menu WHERE name = $1 FOR NO KEY UPDATE")
            .bind(&menu)
            .fetch_one(&mut *holder)
            .await
            .expect("hold the menu");
        let both_wait = async {
            let mut waiting: i64 = 0;
            for _ in 0..500 {
                // The second may wait for the first, which waits for the holder.
                waiting = sqlx::query_scalar(
                    "WITH RECURSIVE waits (pid) AS ( \
                         SELECT $1::int \
                         UNION SELECT a.pid FROM waits w JOIN pg_stat_activity a \
                             ON a.datname = current_database() \
                            AND w.pid = ANY(pg_blocking_pids(a.pid))) \
                     SELECT count(*) - 1 FROM waits",
                )
                .bind(pid)
                .fetch_one(&app.db)
                .await
                .unwrap();
                if waiting == 2 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            holder.rollback().await.unwrap();
            waiting
        };
        let (first, second, waiting) = tokio::join!(under(a, b), under(b, a), both_wait);
        assert_eq!(
            waiting, 2,
            "each save waits for the menu before it reads it"
        );
        assert!(
            first.is_ok() != second.is_ok(),
            "one save is stored and one refused: {first:?} {second:?}"
        );
        let parents = (stored_parent(app, a).await, stored_parent(app, b).await);
        assert!(
            parents == (Some(b), None) || parents == (None, Some(a)),
            "{parents:?}"
        );
    });
}

/// Nor when they read one snapshot from start to end (B400f): under repeatable
/// read a commit does not see what another committed meanwhile, so it cannot
/// check the parent it stores.
#[test]
fn two_saves_under_repeatable_read_never_store_a_loop() {
    run_test(async {
        let app = shared_app().await;
        let menu = fresh_menu(app);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let a = raw_link(app, &menu, live, None).await.unwrap();
        let b = raw_link(app, &menu, live, None).await.unwrap();
        let mut saves = Vec::new();
        for (link, parent) in [(a, b), (b, a)] {
            let mut tx = app.db.begin().await.unwrap();
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await
                .unwrap();
            common::menu_links::hang(&mut *tx, link, Some(parent))
                .await
                .unwrap();
            saves.push(tx);
        }
        for save in saves {
            let _ = save.commit().await;
        }
        let parents = (stored_parent(app, a).await, stored_parent(app, b).await);
        assert_ne!(parents, (Some(b), Some(a)), "a loop is stored");
    });
}

/// Whatever writes a link, a parent is on Live or on the link's own stage
/// (B400f): neither a link under a parent on another stage, nor a parent moved
/// away from a link under it, is stored.
#[test]
fn no_writer_stores_a_parent_on_another_stage() {
    run_test(async {
        let app = shared_app().await;
        let menu = fresh_menu(app);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let (one, two) = (own_stage(app).await, own_stage(app).await);
        let root = raw_link(app, &menu, live, None).await.unwrap();
        let staged = raw_link(app, &menu, one, Some(root)).await.unwrap();
        raw_link(app, &menu, one, Some(staged)).await.unwrap();
        for stage in [live, two] {
            assert!(
                raw_link(app, &menu, stage, Some(staged)).await.is_err(),
                "a link on {stage} under one on {one}"
            );
        }
        for (link, to) in [(root, two), (staged, two)] {
            let moved = sqlx::query("UPDATE item SET stage_id = $1 WHERE id = $2")
                .bind(to)
                .bind(link)
                .execute(&app.db)
                .await;
            assert!(moved.is_err(), "{link} moved away from the link under it");
        }
    });
}

/// A loop stored before the rule stays as it is until somebody ends it
/// (B400f): its links can be renamed, and moved out of it.
#[test]
fn a_loop_already_stored_is_kept_and_can_be_ended() {
    run_test(async {
        let app = shared_app().await;
        let menu = fresh_menu(app);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let a = raw_link(app, &menu, live, None).await.unwrap();
        let b = raw_link(app, &menu, live, Some(a)).await.unwrap();
        // As data from before the rule: written with triggers off.
        let mut tx = common::triggers::begin_without_triggers(&app.db, &["item"]).await;
        common::menu_links::hang(&mut *tx, a, Some(b))
            .await
            .unwrap();
        common::triggers::commit_with_triggers(tx, &["item"]).await;

        let save = |id: Uuid, title: Option<&str>, parent: Option<Option<Uuid>>| {
            trovato_kernel::models::MenuLink::update(
                &app.db,
                id,
                trovato_kernel::models::UpdateMenuLink {
                    menu_name: None,
                    path: None,
                    title: title.map(str::to_string),
                    parent_id: parent,
                    weight: None,
                    hidden: None,
                    plugin: None,
                    stage_id: None,
                },
            )
        };
        save(a, Some("b400f renamed"), None).await.unwrap();
        assert_eq!(stored_parent(app, a).await, Some(b), "the loop is kept");
        assert_eq!(stored_parent(app, b).await, Some(a), "the loop is kept");
        save(a, None, Some(None)).await.unwrap();
        assert_eq!(stored_parent(app, a).await, None, "and can be ended");
        assert_eq!(stored_parent(app, b).await, Some(a));
    });
}

/// The parent select never offers a link its own descendants, so the cycle above
/// is unreachable through the interface as well as refused by it.
#[test]
fn the_parent_select_omits_the_links_own_subtree() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        let root = create_link(
            app,
            &cookies,
            &menu,
            "Root",
            &format!("/{menu}/root"),
            None,
            0,
            false,
        )
        .await;
        let child = create_link(
            app,
            &cookies,
            &menu,
            "Child",
            &format!("/{menu}/child"),
            Some(root),
            0,
            false,
        )
        .await;

        let (_, html) = get_page(
            app,
            &cookies,
            &format!("/admin/structure/menus/{menu}/{root}/edit"),
        )
        .await;

        assert!(
            !html.contains(&child.to_string()),
            "the root's own child must not be offered as its parent"
        );
        assert!(
            html.contains("&lt;Top level&gt;"),
            "the top-level option must be offered"
        );
    });
}

/// Malformed input is rejected with a message, and nothing is written.
#[test]
fn malformed_input_is_rejected_with_a_reason() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);
        let add = format!("/admin/structure/menus/{menu}/add");

        let cases: [(&str, &str, &str); 5] = [
            ("ftp://example.com/", "Another scheme", "absolute path"),
            ("//example.com/", "Protocol relative", "protocol-relative"),
            ("relative", "Relative", "absolute path"),
            // The assertion avoids the quotes on purpose: the message reads
            // "must not contain '..'", and Tera escapes the apostrophes.
            ("/a/../../etc/passwd", "Traversal", "must not contain"),
            ("", "No path", "required"),
        ];

        for (bad_path, title, expected) in cases {
            let (fresh_cookies, form) = get_page(app, &cookies, &add).await;
            let (token, build) = pipeline_fields(&form, LINK_FORM);
            let response = post_form(
                app,
                &fresh_cookies,
                &add,
                &[
                    ("_token", &token),
                    ("_form_build_id", &build),
                    ("title", title),
                    ("path", bad_path),
                    ("parent_id", ""),
                    ("weight", "0"),
                ],
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{bad_path:?} should re-render the form"
            );
            let html = body_text(response).await;
            assert!(
                html.contains(expected),
                "{bad_path:?} should be refused with a message containing {expected:?}, got: {html}"
            );
        }

        let landed: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE menu_name = $1",
        ))
        .bind(&menu)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(landed, 0, "no invalid link may have been written");
    });
}

/// A title is required.
#[test]
fn a_link_without_a_title_is_rejected() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);
        let add = format!("/admin/structure/menus/{menu}/add");

        let (cookies, form) = get_page(app, &cookies, &add).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &add,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "   "),
                ("path", &format!("/{menu}/untitled")),
                ("parent_id", ""),
                ("weight", "0"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("Title is required"));
    });
}

/// A parent in a different menu is refused: it could not render as an ancestor,
/// so accepting it would be a lie about the tree.
#[test]
fn a_parent_from_another_menu_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let here = fresh_menu(app);
        let elsewhere = fresh_menu(app);

        let foreign = create_link(
            app,
            &cookies,
            &elsewhere,
            "Foreign",
            &format!("/{elsewhere}/foreign"),
            None,
            0,
            false,
        )
        .await;

        let add = format!("/admin/structure/menus/{here}/add");
        let (cookies, form) = get_page(app, &cookies, &add).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let response = post_form(
            app,
            &cookies,
            &add,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", "Adopted"),
                ("path", &format!("/{here}/adopted")),
                ("parent_id", &foreign.to_string()),
                ("weight", "0"),
            ],
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            body_text(response)
                .await
                .contains("must be a link in this menu"),
            "a cross-menu parent must be refused with a reason"
        );
    });
}

// =============================================================================
// Delete
// =============================================================================

/// Deleting a link promotes its children to the deleted link's own parent, which
/// is what the listing says will happen.
#[test]
fn deleting_a_link_promotes_its_children_to_its_own_parent() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        let root = create_link(
            app,
            &cookies,
            &menu,
            "Root",
            &format!("/{menu}/root"),
            None,
            0,
            false,
        )
        .await;
        let middle = create_link(
            app,
            &cookies,
            &menu,
            "Middle",
            &format!("/{menu}/middle"),
            Some(root),
            0,
            false,
        )
        .await;
        let leaf = create_link(
            app,
            &cookies,
            &menu,
            "Leaf",
            &format!("/{menu}/leaf"),
            Some(middle),
            0,
            false,
        )
        .await;

        let (cookies, html) =
            get_page(app, &cookies, &format!("/admin/structure/menus/{menu}")).await;
        assert!(
            html.contains("promotes those children"),
            "the listing must say what happens to children"
        );
        // The row's Delete is a link to a page that asks first, saying what
        // happens to the link's child.
        let delete = format!("/admin/structure/menus/{menu}/{middle}/delete");
        assert!(
            html.contains(&format!(r#"href="{delete}""#)),
            "the row must link to its delete confirmation"
        );
        let (cookies, confirm) = get_page(app, &cookies, &delete).await;
        assert!(
            confirm.contains("Its 1 child link will be promoted to its parent"),
            "the confirmation must say what happens to the child, got: {confirm}"
        );
        let (token, build) = pipeline_fields(&confirm, DELETE_FORM);

        let response = post_form(
            app,
            &cookies,
            &delete,
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let gone: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE id = $1",
        ))
        .bind(middle)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(gone, 0, "the deleted link must be gone");

        let leaf_parent: Option<Uuid> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT parent_id FROM {links} l WHERE id = $1",
        ))
        .bind(leaf)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            leaf_parent,
            Some(root),
            "the child must be promoted to the deleted link's parent, not orphaned"
        );
    });
}

// =============================================================================
// Plugin-owned links
// =============================================================================

/// A `menu_link` row owned by a plugin is listed, labelled, and not editable.
#[test]
fn a_plugin_owned_link_is_listed_read_only_and_refuses_edits() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let menu = fresh_menu(app);

        // A core link as well as the plugin-owned one. Two reasons: only a core
        // link has a delete confirmation whose form can be posted at the
        // plugin's, and a mixed menu is the case worth asserting on anyway.
        let editable = create_link(
            app,
            &cookies,
            &menu,
            "Editable",
            &format!("/{menu}/editable"),
            None,
            0,
            false,
        )
        .await;

        // Insert a plugin-owned row directly: no form can create one, which is
        // the property under test.
        let id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        common::menu_links::put(
            &app.db,
            &[common::menu_links::Link {
                id,
                plugin: "trovato_blog".to_string(),
                created: now,
                changed: now,
                ..common::menu_links::Link::new(
                    trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                    &menu,
                    &format!("/{menu}/owned"),
                    "Owned by a plugin",
                )
            }],
        )
        .await;

        let (cookies, html) =
            get_page(app, &cookies, &format!("/admin/structure/menus/{menu}")).await;
        assert!(html.contains("Owned by a plugin"), "it must be listed");
        assert!(
            html.contains("trovato_blog") && html.contains("read-only"),
            "it must be attributed to its plugin and marked read-only, got: {html}"
        );
        assert!(
            !html.contains(&format!("/admin/structure/menus/{menu}/{id}/edit")),
            "no edit link may be offered for a plugin-owned row"
        );

        // And the routes refuse it even when the URL is typed by hand.
        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/menus/{menu}/{id}/edit"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "editing a plugin-owned link must be refused"
        );

        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/menus/{menu}/{id}/delete"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "no delete confirmation may be offered for a plugin-owned link"
        );

        // A valid delete form, built for the core link, still cannot delete
        // the plugin's.
        let (cookies, confirm) = get_page(
            app,
            &cookies,
            &format!("/admin/structure/menus/{menu}/{editable}/delete"),
        )
        .await;
        let (token, build) = pipeline_fields(&confirm, DELETE_FORM);
        let response = post_form(
            app,
            &cookies,
            &format!("/admin/structure/menus/{menu}/{id}/delete"),
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "deleting a plugin-owned link must be refused"
        );

        let still_there: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE id = $1",
        ))
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(still_there, 1, "the refused delete must not have happened");
    });
}

/// The index lists plugin-registered navigation, from the registry rather than
/// from any table, and says it is read-only.
#[test]
fn the_index_lists_plugin_registered_navigation_as_read_only() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;

        let (_, html) = get_page(app, &cookies, "/admin/structure/menus").await;
        assert!(
            html.contains("Plugin-registered navigation"),
            "the index must have a section for tap_menu entries"
        );
        assert!(
            html.contains("not editable here"),
            "the section must say it is read-only, got: {html}"
        );
        // The two menus the theme renders are always offered. Asked for by name:
        // the list has pages, and other tests have menus of their own.
        for menu in ["main", "footer"] {
            let (_, html) =
                get_page(app, &cookies, &format!("/admin/structure/menus?q={menu}")).await;
            assert!(html.contains(&format!("/admin/structure/menus/{menu}")));
        }
    });
}

// =============================================================================
// The rendered site
// =============================================================================

/// A link created through the form appears in the site's navigation on the next
/// request, with no restart.
///
/// This is the property that would have needed kernel plumbing if the menu were
/// read from a registry built at startup. It is not: `inject_site_context`
/// queries `menu_link` per render. The test pins that, so a future change to a
/// cached registry cannot quietly break it.
#[test]
fn a_new_link_appears_in_the_rendered_navigation_without_a_restart() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        let marker = format!("Nav{}", Uuid::now_v7().simple());

        // Before: the marker is nowhere in the front page.
        let front = app
            .request(Request::get("/").body(Body::empty()).unwrap())
            .await;
        let before = body_text(front).await;
        assert!(!before.contains(&marker));

        // The theme renders the "main" menu, so the link goes there.
        let id = create_link(
            app,
            &cookies,
            "main",
            &marker,
            &format!("/nav-{}", Uuid::now_v7().simple()),
            None,
            500,
            false,
        )
        .await;

        let front = app
            .request(Request::get("/").body(Body::empty()).unwrap())
            .await;
        let after = body_text(front).await;
        assert!(
            after.contains(&marker),
            "a link created through the form must render in the navigation immediately"
        );

        // Hiding it takes it back out, again without a restart.
        let edit = format!("/admin/structure/menus/main/{id}/edit");
        let (cookies, form) = get_page(app, &cookies, &edit).await;
        let (token, build) = pipeline_fields(&form, LINK_FORM);
        let path: String = sqlx::query_scalar(common::menu_links::sql(
            "SELECT path FROM {links} l WHERE id = $1",
        ))
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let response = post_form(
            app,
            &cookies,
            &edit,
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("title", &marker),
                ("path", &path),
                ("parent_id", ""),
                ("weight", "500"),
                ("hidden", "1"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let front = app
            .request(Request::get("/").body(Body::empty()).unwrap())
            .await;
        let hidden_render = body_text(front).await;
        assert!(
            !hidden_render.contains(&marker),
            "hiding a link must take it out of the navigation immediately"
        );

        // Clean up: this test writes into the shared "main" menu.
        sqlx::query("DELETE FROM item WHERE kind = 7 AND id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
    });
}

/// Off a hosted site a menu can still be started from its first link, and a
/// name no menu could have is not found before anything is typed.
#[test]
fn the_link_form_opens_only_for_a_name_a_menu_can_have() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app).await;
        for (menu, status) in [
            (fresh_menu(app), StatusCode::OK),
            ("Partner-Links".to_string(), StatusCode::NOT_FOUND),
        ] {
            let path = format!("/admin/structure/menus/{menu}/add");
            let response = app
                .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), &cookies)
                .await;
            assert_eq!(response.status(), status, "{menu}");
        }
    });
}
