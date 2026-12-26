#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B529a: a long text field set to the rich text editor tells the editor's
//! script which formats the person may use and what each keeps, on the item
//! form and on the translation form; a field that is not set to it renders as
//! it did; and what is stored and how it is filtered do not change.
//!
//! The editor itself is tested in `editor/rich-text`. Requires Postgres and
//! Redis (the shared `TestApp`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::content::rich_text;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

async fn body_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    body_of(response).await
}

/// Open the form at `path`, post `fields` with its token, and return the answer.
async fn submit(
    app: &TestApp,
    cookies: &str,
    path: &str,
    form_id: &str,
    fields: &[(&str, &str)],
) -> axum::response::Response {
    let html = get(app, cookies, path).await;
    let form = common::form_in(&html, form_id).unwrap_or_else(|| panic!("no {form_id} at {path}"));
    let mut body = String::new();
    for name in ["_token", "_form_build_id"] {
        let value = common::input_value_in(form, name).unwrap();
        body.push_str(&format!("{name}={}&", urlencoding::encode(&value)));
    }
    for (name, value) in fields {
        body.push_str(&format!("{name}={}&", urlencoding::encode(value)));
    }
    app.request_with_cookies(
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// A type of this test's own with a rich text field and a plain one.
async fn make_type(app: &TestApp) -> String {
    let name = format!("b529a_{}", &Uuid::now_v7().simple().to_string()[20..]);
    app.cleanup_content_type_on_exit(&name);
    let field = |field_name: &str, settings: Value| {
        json!({"field_name": field_name, "field_type": "TextLong", "label": field_name,
               "required": false, "cardinality": 1, "settings": settings})
    };
    app.state
        .content_types()
        .create(
            &name,
            "Rich text test",
            None,
            json!({"fields": [
                field("rich", json!({"editor": "rich_text"})),
                field("boxed", json!({})),
            ]}),
        )
        .await
        .unwrap();
    name
}

async fn make_item(app: &TestApp, item_type: &str, fields: Value) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: "Rich text test".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .unwrap()
        .id;
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// The `textarea` tag named `name`, without its text.
fn textarea<'a>(html: &'a str, name: &str) -> &'a str {
    let at = html
        .find(&format!(r#"name="{name}""#))
        .unwrap_or_else(|| panic!("no field {name}"));
    let start = html[..at].rfind("<textarea").unwrap();
    &html[start..at + html[at..].find('>').unwrap()]
}

/// A JSON attribute of `tag`.
fn json_attribute(tag: &str, name: &str) -> Value {
    let at = tag
        .find(&format!(r#"{name}=""#))
        .unwrap_or_else(|| panic!("no {name} on {tag}"));
    let value = &tag[at + name.len() + 2..];
    let value = value[..value.find('"').unwrap()]
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    serde_json::from_str(&value).unwrap_or_else(|e| panic!("{name}: {e}: {value}"))
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

/// The script, in an address a template writes with its slashes escaped.
const LIBRARY: &str = "rich-text-editor.js";

#[test]
fn the_item_form_offers_the_editor_the_formats_the_person_may_use() {
    run_test(async {
        let app = shared_app().await;
        let item_type = make_type(app).await;
        let admin = common::owned_login(app, "b529a_admin", true).await.1;
        let (_, cookies) = common::user_holding(
            app,
            "b529a_editor",
            &[&format!("create {item_type} content"), "use filtered_html"],
        )
        .await;

        // The admin form and the front end one, each with its own template.
        for path in ["/admin/content/add", "/item/add"] {
            let html = get(app, &admin, &format!("{path}/{item_type}")).await;
            let rich = textarea(&html, "rich");
            assert!(rich.contains(r#"data-rich-text="rich""#), "{path}: {rich}");
            let formats = json_attribute(rich, "data-formats");
            for format in ["filtered_html", "full_html", "markdown", "plain_text"] {
                assert!(formats.get(format).is_some(), "{path}: {format}");
            }
            let words = json_attribute(rich, "data-strings");
            assert_eq!(words["toolbar"], "Formatting for {label}");
            assert_eq!(words["bold"], "Bold");
            assert_eq!(html.matches(LIBRARY).count(), 1, "{path}");
            // The other field is the textarea it was.
            assert!(!textarea(&html, "boxed").contains("data-"), "{path}");
        }

        let html = get(app, &cookies, &format!("/item/add/{item_type}")).await;
        let formats = json_attribute(textarea(&html, "rich"), "data-formats");
        assert!(formats.get("filtered_html").is_some());
        assert!(formats.get("full_html").is_none(), "not theirs to use");
    });
}

/// A stored value whose format the person may not use stays read only, with no
/// editor and nothing said of that format.
#[test]
fn a_value_in_a_format_the_person_may_not_use_has_no_editor() {
    run_test(async {
        let app = shared_app().await;
        let item_type = make_type(app).await;
        let item = make_item(
            app,
            &item_type,
            json!({"rich": {"value": "<p>a</p>", "format": "full_html"}}),
        )
        .await;
        let (_, cookies) = common::user_holding(
            app,
            "b529a_locked",
            &["edit any content", "use filtered_html"],
        )
        .await;
        let html = get(app, &cookies, &format!("/item/{item}/edit")).await;
        let rich = textarea(&html, "rich");
        assert!(rich.contains("disabled"), "{rich}");
        assert!(!rich.contains("data-rich-text"), "{rich}");
        assert!(!html.contains(LIBRARY));
    });
}

/// A guard, true before the editor too: what is posted is stored and filtered
/// as it was, whatever a page's script did or did not do.
#[test]
fn a_posted_value_is_stored_and_filtered_as_before() {
    run_test(async {
        let app = shared_app().await;
        let item_type = make_type(app).await;
        let item = make_item(app, &item_type, json!({})).await;
        let admin = common::owned_login(app, "b529a_store", true).await.1;
        let posted = "<p>Kept <strong>bold</strong></p><script>alert('b529a')</script>";
        let path = format!("/admin/content/{item}/edit");
        let response = submit(
            app,
            &admin,
            &path,
            &format!("item_edit_{item_type}"),
            &[
                ("title", "Stored"),
                ("rich", posted),
                ("rich_format", "filtered_html"),
                ("status", "1"),
                ("_status_rendered", "1"),
            ],
        )
        .await;
        assert!(response.status().is_redirection(), "{}", response.status());
        let stored: Value = sqlx::query_scalar("SELECT fields -> 'rich' FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, json!({"value": posted, "format": "filtered_html"}));
        let page = get(app, &admin, &format!("/item/{item}")).await;
        assert!(page.contains("<p>Kept <strong>bold</strong></p>"), "{page}");
        assert!(!page.contains("alert('b529a')"));
    });
}

#[test]
fn the_translation_form_has_the_editor_in_the_originals_format() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        let item_type = make_type(app).await;
        let text = json!({"value": "<p>One</p>", "format": "filtered_html"});
        let item = make_item(app, &item_type, json!({"rich": text, "boxed": text})).await;
        let path = format!("/admin/content/{item}/translate/it");

        let admin = common::owned_login(app, "b529a_translate", true).await.1;
        let html = get(app, &admin, &path).await;
        let rich = textarea(&html, "rich");
        assert_eq!(
            keys(&json_attribute(rich, "data-formats")),
            ["filtered_html"]
        );
        assert_eq!(json_attribute(rich, "data-strings")["link"], "Link");
        assert!(html.contains(LIBRARY));
        assert!(!textarea(&html, "boxed").contains("data-"));

        let response = submit(
            app,
            &admin,
            &path,
            "content_translation_form",
            &[("title", "Uno"), ("rich", "<p>Uno</p>")],
        )
        .await;
        assert!(response.status().is_redirection(), "{}", response.status());
        let stored: Value = sqlx::query_scalar(
            "SELECT fields -> 'rich' FROM item_translation WHERE item_id = $1 AND language = 'it'",
        )
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            stored,
            json!({"value": "<p>Uno</p>", "format": "filtered_html"})
        );

        // Someone who may not use the original's format gets the plain box.
        let item = make_item(
            app,
            &item_type,
            json!({"rich": {"value": "<p>One</p>", "format": "full_html"}}),
        )
        .await;
        let path = format!("/admin/content/{item}/translate/it");
        let (_, cookies) = common::user_holding(
            app,
            "b529a_translator",
            &[
                "access administration pages",
                "translate content",
                "edit any content",
            ],
        )
        .await;
        let html = get(app, &cookies, &path).await;
        assert!(!textarea(&html, "rich").contains("data-rich-text"));
    });
}

#[test]
fn an_administrator_chooses_the_editor_on_the_field_page() {
    run_test(async {
        let app = shared_app().await;
        let item_type = make_type(app).await;
        let admin = common::owned_login(app, "b529a_field", true).await.1;
        let path = format!("/admin/structure/types/{item_type}/fields/boxed/edit");
        let html = get(app, &admin, &path).await;
        assert!(html.contains("How people edit this field"));

        for (posted, accepted) in [("rich_text", true), ("wysiwyg", false), ("plain", true)] {
            let response = submit(
                app,
                &admin,
                &path,
                "field_edit_form",
                &[("label", "Boxed"), ("cardinality", "1"), ("editor", posted)],
            )
            .await;
            assert_eq!(response.status().is_redirection(), accepted, "{posted}");
            let def = app.state.content_types().get(&item_type).unwrap();
            let field = def.fields.iter().find(|f| f.field_name == "boxed").unwrap();
            let expected = if posted == "plain" {
                "plain"
            } else {
                "rich_text"
            };
            assert_eq!(rich_text::editor_of(field), expected, "after {posted}");
        }

        // Only a long text field has the choice, and a new one starts rich.
        app.state
            .content_types()
            .add_field(&item_type, "extra", "Extra", "text_long")
            .await
            .unwrap();
        app.state
            .content_types()
            .add_field(&item_type, "short", "Short", "text")
            .await
            .unwrap();
        let def = app.state.content_types().get(&item_type).unwrap();
        let settings = |name: &str| {
            let field = def.fields.iter().find(|f| f.field_name == name).unwrap();
            field.settings.clone()
        };
        assert_eq!(settings("extra"), json!({"editor": "rich_text"}));
        assert_eq!(settings("short"), json!({}));
        let html = get(app, &admin, &path.replace("boxed", "short")).await;
        assert!(!html.contains("How people edit this field"));
    });
}

/// A site being installed gets the editor on its Basic page body; a site that
/// was installed before this change keeps the plain box, whatever the plugins
/// declare at the next start.
#[test]
fn a_fresh_install_has_the_editor_and_a_running_site_does_not() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b529a_install").await;
        trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
        let editor = |item_type: &'static str, field: &'static str| {
            let pool = db.pool().clone();
            async move {
                sqlx::query_scalar::<_, Option<String>>(
                    "SELECT f -> 'settings' ->> 'editor' FROM item_type, \
                     jsonb_array_elements(settings -> 'fields') f \
                     WHERE type = $1 AND f ->> 'field_name' = $2",
                )
                .bind(item_type)
                .bind(field)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let boot = || {
            let url = db.url();
            TestApp::with_config(move |config| {
                config.database_url = url;
                config.plugins_dirs = vec![common::project_root().join("plugins")];
            })
        };

        // The blog's row as a version before this change left it.
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) VALUES ('blog', 'Blog Post', \
             'trovato_blog', '{\"fields\": [{\"field_name\": \"field_body\", \"field_type\": \
             \"TextLong\", \"label\": \"Body\", \"cardinality\": 1, \"settings\": {}}]}')",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let app = boot().await;
        assert_eq!(editor("blog", "field_body").await, None, "a running site");
        assert_eq!(editor("page", "body").await, None, "a running site");

        // The site's own choice outlives a start too.
        sqlx::query(
            "UPDATE item_type SET settings = jsonb_set(settings, \
             '{fields,0,settings,editor}', '\"plain\"') WHERE type = 'blog'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        drop(app);
        let app = boot().await;
        assert_eq!(editor("blog", "field_body").await.as_deref(), Some("plain"));

        sqlx::query("DELETE FROM item_type WHERE type = 'blog'")
            .execute(db.pool())
            .await
            .unwrap();
        drop(app);
        let app = boot().await;
        assert_eq!(
            editor("blog", "field_body").await.as_deref(),
            Some("rich_text"),
            "a type that is new to the site"
        );
        trovato_kernel::services::install::finish_site_setup(db.pool(), "Fresh", None, None)
            .await
            .map_err(|_| "site setup")
            .unwrap();
        assert_eq!(editor("page", "body").await.as_deref(), Some("rich_text"));
        drop(app);
        drop(db);
    });
}
