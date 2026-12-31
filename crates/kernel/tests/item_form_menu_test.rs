#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Menu settings on the item form (B157b: K-item-form-menu).
//!
//! The item forms had no menu settings, so a page could be put in the main
//! menu only from the menu admin, after it was saved. Drupal's node form has
//! "Provide a menu link" with a title and a parent. Every item form now has
//! them for whoever may edit the menus: checked, the save creates or updates a
//! link to the item that the site's main menu shows; unchecked, it removes it.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use trovato_kernel::models::CreateMenuLink;
use uuid::Uuid;

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let Some(vat) = tag.find(r#"value=""#) else {
        return Some(String::new());
    };
    let vat = vat + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// The rendered item form in `html`, from its `<form` on.
fn item_form(html: &str) -> &str {
    let at = html.find(r#"name="_form_build_id""#).unwrap();
    &html[html[..at].rfind("<form").unwrap()..]
}

/// The form's tokens and the hidden menu inputs exactly as it rendered them.
fn rendered_fields(form: &str) -> String {
    let field = |name: &str| {
        let value = input_value(form, name).unwrap_or_else(|| panic!("the form renders {name}"));
        format!("{name}={}", urlencoding::encode(&value))
    };
    [
        field("_token"),
        field("_form_build_id"),
        field("_menu_rendered"),
        field("_menu_link"),
    ]
    .join("&")
}

async fn post(app: &TestApp, cookies: &str, uri: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    (status, location)
}

/// Open `form_uri`, post it with `fields` after what it rendered, and return
/// the status and the page it lands on.
async fn submit(
    app: &TestApp,
    cookies: &str,
    form_uri: &str,
    fields: &str,
) -> (StatusCode, String) {
    let (status, html) = get(app, cookies, form_uri).await;
    assert_eq!(status, StatusCode::OK, "GET {form_uri}");
    let form = item_form(&html);
    assert!(
        form.contains(r#"name="menu_enabled""#),
        "{form_uri} has the menu settings"
    );
    let (status, location) = post(
        app,
        cookies,
        form_uri,
        format!("{}&{fields}", rendered_fields(form)),
    )
    .await;
    assert!(status.is_redirection(), "{form_uri}: {status}");
    let (_, landing) = get(app, cookies, &location).await;
    (status, landing)
}

async fn links_to(app: &TestApp, id: Uuid) -> Vec<(String, String, i32)> {
    sqlx::query_as(common::menu_links::sql(
        "SELECT menu_name, title, weight FROM {links} l WHERE path = $1",
    ))
    .bind(format!("/item/{id}"))
    .fetch_all(&app.db)
    .await
    .unwrap()
}

async fn link_row(app: &TestApp, id: Uuid) -> (String, Option<Uuid>, Uuid, i64) {
    sqlx::query_as(common::menu_links::sql(
        "SELECT menu_name, parent_id, stage_id, changed FROM {links} l WHERE id = $1",
    ))
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

fn forget(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let path = format!("/item/{id}");
        sqlx::query(common::menu_links::sql(
            "DELETE FROM item WHERE id IN (SELECT id FROM {links} l WHERE l.path = $1)",
        ))
        .bind(&path)
        .execute(&pool)
        .await
        .expect("remove the links");
        sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(&path)
            .execute(&pool)
            .await
            .expect("remove the page's address");
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("remove the page");
        trovato_kernel::menu::invalidate_config_menus();
    });
}

/// A menu link outside the item form, removed after the test.
async fn other_link(
    app: &TestApp,
    menu: &str,
    path: &str,
    title: &str,
    parent: Option<Uuid>,
    weight: i32,
) -> Uuid {
    let link = app
        .state
        .menu_links()
        .create(CreateMenuLink {
            menu_name: Some(menu.to_string()),
            path: path.to_string(),
            title: title.to_string(),
            parent_id: parent,
            weight: Some(weight),
            hidden: None,
            plugin: None,
            stage_id: None,
        })
        .await
        .unwrap();
    let pool = app.db.clone();
    let id = link.id;
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE kind = 7 AND id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("remove the links");
        trovato_kernel::menu::invalidate_config_menus();
    });
    id
}

async fn admin_cookies(app: &TestApp, prefix: &str) -> String {
    let name = common::username(prefix);
    app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await
}

fn tag() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A page made through the add form with a main menu link, and its id.
async fn page_with_link(app: &TestApp, cookies: &str, title: &str, fields: &str) -> Uuid {
    submit(
        app,
        cookies,
        "/item/add/page",
        &format!(
            "title={}&status=1&_status_rendered=1&menu_enabled=1&{fields}",
            urlencoding::encode(title)
        ),
    )
    .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE kind = 0 AND title = $1")
        .bind(title)
        .fetch_one(&app.db)
        .await
        .unwrap();
    forget(app, id);
    id
}

async fn item_link_id(app: &TestApp, id: Uuid) -> Uuid {
    sqlx::query_scalar(common::menu_links::sql(
        "SELECT id FROM {links} l WHERE path = $1",
    ))
    .bind(format!("/item/{id}"))
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// A page saved with "Provide a menu link" is in the main menu; the edit form
/// shows the link and changes it; unchecked, the link goes.
#[test]
fn the_item_form_puts_the_item_in_the_main_menu() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu").await;
        let tag = tag();
        let title = format!("B157b menu {tag}");
        let link_title = format!("Menu {tag}");

        // The front page's menu is rendered (and cached) before the save, so
        // seeing the link after it means the save refreshed the menus.
        let (_, front) = get(app, &cookies, "/").await;
        assert!(!front.contains(&link_title));
        let id = page_with_link(
            app,
            &cookies,
            &title,
            &format!(
                "menu_title={}&menu_parent=main%3A&menu_weight=5",
                urlencoding::encode(&link_title)
            ),
        )
        .await;
        assert_eq!(
            links_to(app, id).await,
            vec![("main".to_string(), link_title.clone(), 5)]
        );
        let (_, front) = get(app, &cookies, "/").await;
        assert!(front.contains(&link_title), "the main menu shows the link");

        // The admin edit form shows the link and moves it to the footer.
        let edit = format!("/admin/content/{id}/edit");
        let (_, html) = get(app, &cookies, &edit).await;
        assert!(html.contains(&link_title), "the edit form shows the link");
        let renamed = format!("Footer {tag}");
        submit(
            app,
            &cookies,
            &edit,
            &format!(
                "title={}&menu_enabled=1&menu_title={}&menu_parent=footer%3A&menu_weight=0",
                urlencoding::encode(&title),
                urlencoding::encode(&renamed)
            ),
        )
        .await;
        assert_eq!(
            links_to(app, id).await,
            vec![("footer".to_string(), renamed, 0)],
            "one link, updated, not a second"
        );

        // Unchecked, the link is removed.
        submit(
            app,
            &cookies,
            &format!("/item/{id}/edit"),
            &format!("title={}&menu_title=x", urlencoding::encode(&title)),
        )
        .await;
        assert!(links_to(app, id).await.is_empty());
    });
}

/// The parent select lists a menu as the menu admin does, in tree order with
/// each level indented, and leaves out the item's own link and the links
/// under it; posting one of those as the parent changes nothing.
#[test]
fn the_parent_select_is_the_menu_tree_without_the_items_own_branch() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu_tree").await;
        let tag = tag();
        // Weights the reverse of the tree, so weight order alone would list
        // the grandchild first.
        let top = other_link(
            app,
            "footer",
            &format!("/b157b-a-{tag}"),
            &format!("Top {tag}"),
            None,
            5,
        )
        .await;
        let mid = other_link(
            app,
            "footer",
            &format!("/b157b-b-{tag}"),
            &format!("Mid {tag}"),
            Some(top),
            0,
        )
        .await;
        other_link(
            app,
            "footer",
            &format!("/b157b-c-{tag}"),
            &format!("Low {tag}"),
            Some(mid),
            -5,
        )
        .await;
        let (_, html) = get(app, &cookies, "/item/add/page").await;
        let at = |text: &str| html.find(text).unwrap_or_else(|| panic!("{text} offered"));
        assert!(at(&format!("— Top {tag}")) < at(&format!("— — Mid {tag}")));
        assert!(at(&format!("— — Mid {tag}")) < at(&format!("— — — Low {tag}")));

        // The item's link with a link under it: neither is offered as its
        // parent, and posting the one under it is refused.
        let title = format!("B157b menu branch {tag}");
        let id = page_with_link(app, &cookies, &title, "menu_parent=footer%3A").await;
        let own = item_link_id(app, id).await;
        let child = other_link(
            app,
            "footer",
            &format!("/b157b-d-{tag}"),
            &format!("Child {tag}"),
            Some(own),
            0,
        )
        .await;
        let edit = format!("/item/{id}/edit");
        let (_, html) = get(app, &cookies, &edit).await;
        assert!(!html.contains(&format!("footer:{own}")));
        assert!(!html.contains(&format!("footer:{child}")));
        let (_, landing) = submit(
            app,
            &cookies,
            &edit,
            &format!(
                "title={}&menu_enabled=1&menu_title=x&menu_parent=footer%3A{child}",
                urlencoding::encode(&title)
            ),
        )
        .await;
        assert_eq!(link_row(app, own).await.1, None, "no cycle written");
        assert!(landing.contains("the parent link chosen is no longer available"));
    });
}

/// A link moved to the other menu takes the links under it along, so the old
/// menu does not grow top-level links that were under it.
#[test]
fn moving_the_link_to_the_other_menu_moves_the_links_under_it() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu_move").await;
        let tag = tag();
        let title = format!("B157b menu move {tag}");
        let id = page_with_link(app, &cookies, &title, "menu_parent=main%3A").await;
        let own = item_link_id(app, id).await;
        let child = other_link(
            app,
            "main",
            &format!("/b157b-e-{tag}"),
            &format!("Under {tag}"),
            Some(own),
            0,
        )
        .await;
        let grandchild = other_link(
            app,
            "main",
            &format!("/b157b-f-{tag}"),
            &format!("Deeper {tag}"),
            Some(child),
            0,
        )
        .await;

        submit(
            app,
            &cookies,
            &format!("/item/{id}/edit"),
            &format!(
                "title={}&menu_enabled=1&menu_title=x&menu_parent=footer%3A",
                urlencoding::encode(&title)
            ),
        )
        .await;
        for link in [own, child, grandchild] {
            assert_eq!(link_row(app, link).await.0, "footer");
        }
        assert_eq!(link_row(app, child).await.1, Some(own), "still under it");
    });
}

/// A save whose menu settings cannot be applied leaves the link as it was
/// and says so on the page it lands on: a parent deleted while the form was
/// open, and a move into a menu that already has a link to the item.
#[test]
fn a_menu_change_that_cannot_be_made_leaves_the_link_and_says_so() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu_refuse").await;
        let tag = tag();
        let parent = other_link(
            app,
            "main",
            &format!("/b157b-g-{tag}"),
            &format!("Parent {tag}"),
            None,
            0,
        )
        .await;
        let title = format!("B157b menu refuse {tag}");
        let id = page_with_link(
            app,
            &cookies,
            &title,
            &format!("menu_parent=main%3A{parent}"),
        )
        .await;
        let own = item_link_id(app, id).await;
        assert_eq!(link_row(app, own).await.1, Some(parent));

        // The parent goes while the edit form is open.
        let edit = format!("/item/{id}/edit");
        let (_, html) = get(app, &cookies, &edit).await;
        let form = item_form(&html).to_string();
        app.state.menu_links().delete(parent).await.unwrap();
        let (_, location) = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&title={}&menu_enabled=1&menu_title=x&menu_parent=main%3A{parent}",
                rendered_fields(&form),
                urlencoding::encode(&title)
            ),
        )
        .await;
        let (_, landing) = get(app, &cookies, &location).await;
        assert!(landing.contains("the parent link chosen is no longer available"));
        let (menu, _, _, _) = link_row(app, own).await;
        assert_eq!(menu, "main");
        assert_eq!(
            links_to(app, id).await[0].1,
            title,
            "the title is unchanged too"
        );

        // The footer already has a link to the item (from the menu admin):
        // moving this one there cannot be done.
        other_link(
            app,
            "footer",
            &format!("/item/{id}"),
            &format!("Footer copy {tag}"),
            None,
            0,
        )
        .await;
        let (_, landing) = submit(
            app,
            &cookies,
            &edit,
            &format!(
                "title={}&menu_enabled=1&menu_title=x&menu_parent=footer%3A",
                urlencoding::encode(&title)
            ),
        )
        .await;
        assert!(landing.contains("The menu link could not be saved."));
        assert_eq!(link_row(app, own).await.0, "main");
    });
}

/// A menu that has all the levels it may have takes no link under its deepest: the
/// page is saved, and the person is told why it has no menu link.
#[test]
fn a_menu_at_its_limit_says_so_on_the_item_form() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "bg15u_menu_limit").await;
        let tag = tag();
        let first = other_link(
            app,
            "footer",
            &format!("/bg15u-limit-{tag}-1"),
            &format!("Level 1 {tag}"),
            None,
            0,
        )
        .await;
        let levels: i32 = sqlx::query_scalar(
            "SELECT max_depth FROM menu WHERE name = 'footer' \
             AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        let mut parent = Some(first);
        for level in 2..=levels {
            let link = other_link(
                app,
                "footer",
                &format!("/bg15u-limit-{tag}-{level}"),
                &format!("Level {level} {tag}"),
                parent,
                0,
            )
            .await;
            parent = Some(link);
        }
        let title = format!("BG15u menu limit {tag}");
        let (_, landing) = submit(
            app,
            &cookies,
            "/item/add/page",
            &format!(
                "title={}&status=1&_status_rendered=1&menu_enabled=1&menu_parent=footer%3A{}",
                urlencoding::encode(&title),
                parent.expect("a menu has a level")
            ),
        )
        .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE kind = 0 AND title = $1")
            .bind(&title)
            .fetch_one(&app.db)
            .await
            .expect("the page is saved");
        forget(app, id);
        assert!(links_to(app, id).await.is_empty());
        assert!(
            landing.contains(&format!("the {levels} levels this menu has")),
            "the reason is not given: {landing}"
        );
    });
}

/// The save changes only the link the form showed: a link added while the
/// form was open is not removed by its unchecked box.
#[test]
fn a_link_added_while_the_form_was_open_is_left_alone() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu_meanwhile").await;
        let tag = tag();
        let title = format!("B157b menu meanwhile {tag}");
        submit(
            app,
            &cookies,
            "/item/add/page",
            &format!(
                "title={}&status=1&_status_rendered=1",
                urlencoding::encode(&title)
            ),
        )
        .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE kind = 0 AND title = $1")
            .bind(&title)
            .fetch_one(&app.db)
            .await
            .unwrap();
        forget(app, id);

        let edit = format!("/item/{id}/edit");
        let (_, html) = get(app, &cookies, &edit).await;
        let form = item_form(&html).to_string();
        other_link(
            app,
            "main",
            &format!("/item/{id}"),
            &format!("Added {tag}"),
            None,
            0,
        )
        .await;
        let (_, location) = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&title={}",
                rendered_fields(&form),
                urlencoding::encode(&title)
            ),
        )
        .await;
        assert_eq!(links_to(app, id).await.len(), 1, "the link is kept");
        let (_, landing) = get(app, &cookies, &location).await;
        assert!(landing.contains("it was changed elsewhere while the form was open"));
    });
}

/// A link written as the item's address leads to the item, and is not the link the
/// form shows: the form's own is written `/item/{id}`. Saving leaves it alone.
#[test]
fn a_link_written_as_an_address_is_not_the_forms_own() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "bg15u_menu_address").await;
        let tag = tag();
        let title = format!("BG15u address {tag}");
        submit(
            app,
            &cookies,
            "/item/add/page",
            &format!(
                "title={}&status=1&_status_rendered=1",
                urlencoding::encode(&title)
            ),
        )
        .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE kind = 0 AND title = $1")
            .bind(&title)
            .fetch_one(&app.db)
            .await
            .unwrap();
        forget(app, id);
        let address = format!("/bg15u-{tag}");
        trovato_kernel::models::UrlAlias::create(
            &app.db,
            trovato_kernel::models::CreateUrlAlias {
                source: format!("/item/{id}"),
                alias: address.clone(),
                language: None,
                stage_id: None,
            },
        )
        .await
        .unwrap();
        let link = other_link(app, "main", &address, &format!("By hand {tag}"), None, 0).await;
        let target: Option<Uuid> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT target_id FROM {links} l WHERE id = $1",
        ))
        .bind(link)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(target, Some(id), "the link leads to the page");

        let edit = format!("/item/{id}/edit");
        let (_, html) = get(app, &cookies, &edit).await;
        let form = item_form(&html);
        let box_at = form.find(r#"name="menu_enabled""#).expect("the box");
        let start = form[..box_at].rfind('<').unwrap();
        let end = box_at + form[box_at..].find('>').unwrap();
        assert!(
            !form[start..end].contains("checked"),
            "{}",
            &form[start..end]
        );
        submit(
            app,
            &cookies,
            &edit,
            &format!(
                "title={}&status=1&_status_rendered=1",
                urlencoding::encode(&title)
            ),
        )
        .await;
        let kept: Option<String> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT path FROM {links} l WHERE id = $1",
        ))
        .bind(link)
        .fetch_optional(&app.db)
        .await
        .unwrap();
        assert_eq!(kept.as_deref(), Some(address.as_str()), "it is left alone");
    });
}

/// Saving the item with its menu settings as they were writes nothing to the
/// menu, so an ordinary edit does not refresh the site's menus.
#[test]
fn unchanged_menu_settings_write_nothing() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu_same").await;
        let tag = tag();
        let title = format!("B157b menu same {tag}");
        let link_title = format!("Same {tag}");
        let id = page_with_link(
            app,
            &cookies,
            &title,
            &format!(
                "menu_title={}&menu_parent=main%3A&menu_weight=3",
                urlencoding::encode(&link_title)
            ),
        )
        .await;
        let own = item_link_id(app, id).await;
        sqlx::query("UPDATE item SET changed = 0 WHERE id = $1")
            .bind(own)
            .execute(&app.db)
            .await
            .unwrap();
        submit(
            app,
            &cookies,
            &format!("/item/{id}/edit"),
            &format!(
                "title={}&body=changed&menu_enabled=1&menu_title={}&menu_parent=main%3A&menu_weight=3",
                urlencoding::encode(&title),
                urlencoding::encode(&link_title)
            ),
        )
        .await;
        assert_eq!(link_row(app, own).await.3, 0, "the link was not rewritten");
    });
}

/// An item on a stage other than Live gets its link on that stage, so the
/// link goes live with the item and not before it.
#[test]
fn a_staged_items_link_is_on_its_stage() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_cookies(app, "b157b_menu_stage").await;
        let name = common::username("b157b_menu_stage_author");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author = common::user_id_of(app, &name).await;
        let stage = common::create_test_stage(app, "b157b_menu").await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM stage WHERE id = $1")
                .bind(stage)
                .execute(&pool)
                .await;
        });
        let tag = tag();
        let title = format!("B157b menu staged {tag}");
        let item = app
            .state
            .items()
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: "page".to_string(),
                    title: title.clone(),
                    author_id: author,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(stage),
                    language: None,
                    log: None,
                },
                &trovato_kernel::tap::UserContext::administrator(
                    author,
                    vec!["administer site".to_string()],
                ),
            )
            .await
            .unwrap();
        forget(app, item.id);
        assert_eq!(item.stage_id, stage);

        submit(
            app,
            &cookies,
            &format!("/admin/content/{}/edit", item.id),
            &format!(
                "title={}&menu_enabled=1&menu_title=x&menu_parent=main%3A",
                urlencoding::encode(&title)
            ),
        )
        .await;
        let own = item_link_id(app, item.id).await;
        assert_eq!(
            link_row(app, own).await.2,
            stage,
            "on the item's stage, not Live"
        );
    });
}

/// Without the menu permission there are no menu settings, and a posted
/// link is not written.
#[test]
fn an_author_without_the_menu_permission_gets_no_menu_settings() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) = common::user_holding(
            app,
            "b157b_menu_author",
            &["access content", "create page content"],
        )
        .await;
        let (status, html) = get(app, &cookies, "/item/add/page").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!html.contains(r#"name="menu_enabled""#));

        let form = item_form(&html);
        let title = format!("B157b nomenu {}", tag());
        let body = format!(
            "_token={}&_form_build_id={}&title={}&_menu_rendered=1&_menu_link=&menu_enabled=1&menu_parent=main%3A",
            urlencoding::encode(&input_value(form, "_token").unwrap()),
            urlencoding::encode(&input_value(form, "_form_build_id").unwrap()),
            urlencoding::encode(&title)
        );
        post(app, &cookies, "/item/add/page", body).await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE kind = 0 AND title = $1")
            .bind(&title)
            .fetch_one(&app.db)
            .await
            .expect("the page saved");
        forget(app, id);
        assert!(links_to(app, id).await.is_empty(), "no link written");
    });
}
