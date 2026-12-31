#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Comments can have their own fields (BG11 part 10): a comment type is an item
//! type of the kind `comment`, a content type names the one its comments are
//! of, and what the type's fields hold is written, checked, shown and kept
//! from who may not see it as the fields of any other item are.
//!
//! Requires Postgres and Redis (the shared `TestApp`) and the fixture plugin
//! `test_comment_taps` (`./scripts/ci-build-plugins.sh`).

mod common;

use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::item_type::{CreateItemType, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// =============================================================================
// What a test makes
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Remove the type `name`, its items and the comments on them when the test
/// ends, whichever type those comments are of.
fn forget_type(app: &TestApp, name: &str) {
    app.cleanup_content_type_on_exit(name);
    let (pool, name) = (app.db.clone(), name.to_string());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item_aggregate WHERE name = 'comments' AND key IN \
             (SELECT id::text FROM item WHERE type = $1)",
            "DELETE FROM url_alias WHERE source IN \
             (SELECT '/item/' || id::text FROM item WHERE type = $1)",
            "DELETE FROM item WHERE host_id IN (SELECT id FROM item WHERE type = $1)",
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&name).execute(&pool).await;
        }
    });
}

/// A whole number from 1 to 5.
fn rating(required: bool) -> Value {
    json!({ "field_name": "rating", "field_type": "Integer", "label": "Rating",
            "required": required, "cardinality": 1,
            "settings": { "constraints": { "min": 1, "max": 5 } } })
}

/// A line of text named `name`.
fn text(name: &str, label: &str) -> Value {
    json!({ "field_name": name, "field_type": { "Text": { "max_length": null } }, "label": label,
            "required": false, "cardinality": 1, "settings": {} })
}

/// What every comment type is made of, with `extra` fields after it.
fn comment_settings(extra: &[Value]) -> Value {
    let mut fields = vec![
        json!({ "field_name": "body", "field_type": "TextLong", "label": "Comment",
                "required": false, "cardinality": 1, "settings": {} }),
        json!({ "field_name": "parent", "field_type": { "RecordReference": "comment" },
                "label": "In reply to", "required": false, "cardinality": 1,
                "settings": { "system": true } }),
        json!({ "field_name": "tombstone", "field_type": "Boolean", "label": "Deleted",
                "required": false, "cardinality": 1, "settings": { "system": true } }),
    ];
    fields.extend_from_slice(extra);
    json!({ "has_page": false, "title_label": "Subject", "title_constraints": { "max_length": 255 },
            "rules": [{ "at_least_one": ["title", "body"] }], "fields": fields })
}

/// A comment type with `extra` fields, removed when the test ends.
async fn comment_type(app: &TestApp, extra: &[Value]) -> String {
    let name = format!("bg11p10_c{}", suffix());
    forget_type(app, &name);
    let settings = comment_settings(extra);
    ItemType::upsert(
        &app.db,
        CreateItemType {
            type_name: name.clone(),
            label: name.clone(),
            description: None,
            has_title: Some(true),
            title_label: Some("Subject".to_string()),
            plugin: "core".to_string(),
            settings: Some(settings.clone()),
            kind: "comment".to_string(),
        },
    )
    .await
    .expect("store the comment type");
    app.state
        .content_types()
        .replace(&name, &name, None, settings)
        .await
        .expect("register the comment type");
    name
}

/// A content type whose comments are of `comments`, removed with its items
/// when the test ends.
async fn host_type(app: &TestApp, comments: Option<&str>) -> String {
    app.ensure_plugin_enabled("trovato_comments").await;
    let name = format!("bg11p10_h{}", suffix());
    forget_type(app, &name);
    let mut settings = json!({ "fields": [], "comment_mode": "open" });
    if let Some(comments) = comments {
        settings["comment_type"] = json!(comments);
    }
    app.state
        .content_types()
        .replace(&name, &name, None, settings)
        .await
        .expect("register the host type");
    name
}

/// A published item of `item_type`.
async fn host_of(app: &TestApp, item_type: &str, title: &str) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: None,
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create the host")
        .id
}

/// What a commenter needs to post and edit without review, whatever the site's
/// default status is.
const COMMENTER: &[&str] = &[
    "access content",
    "post comments",
    "skip comment approval",
    "edit own comments",
];

/// A signed in account holding `permissions`, deleted when the test ends.
async fn account(app: &TestApp, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
    common::user_holding(app, prefix, permissions).await
}

/// An administrator's cookies.
async fn administrator(app: &TestApp) -> String {
    common::owned_login(app, "bg11p10-admin", true).await.1
}

// =============================================================================
// Requests
// =============================================================================

struct Answer {
    status: StatusCode,
    location: String,
    html: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.html).unwrap_or_else(|e| panic!("{e}: {}", self.html))
    }
}

async fn send(app: &TestApp, cookies: &str, request: Request<Body>) -> Answer {
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read the body");
    Answer {
        status,
        location,
        html: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> Answer {
    let request = Request::get(uri)
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::empty())
        .unwrap();
    send(app, cookies, request).await
}

/// The page at `uri`, which must open.
async fn page(app: &TestApp, cookies: &str, uri: &str) -> String {
    let answer = get(app, cookies, uri).await;
    assert_eq!(answer.status, StatusCode::OK, "GET {uri}: {}", answer.html);
    answer.html
}

fn encoded(start: String, pairs: &[(&str, &str)]) -> String {
    pairs.iter().fold(start, |body, (name, value)| {
        format!(
            "{body}&{}={}",
            urlencoding::encode(name),
            urlencoding::encode(value)
        )
    })
}

/// Open `uri`, and post its form `form_id` to `to` with `pairs`.
async fn submit(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    form_id: &str,
    to: &str,
    pairs: &[(&str, &str)],
) -> Answer {
    let html = page(app, cookies, uri).await;
    assert!(
        common::form_in(&html, form_id).is_some(),
        "{uri} has no form {form_id}: {html}"
    );
    let body = encoded(common::form_fields(&html, form_id), pairs);
    let request = Request::post(to)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::from(body))
        .unwrap();
    send(app, cookies, request).await
}

/// Post the comment form of `host` with `pairs`.
async fn say(app: &TestApp, cookies: &str, host: Uuid, pairs: &[(&str, &str)]) -> Answer {
    let to = format!("/api/v1/item/{host}/comments");
    submit(
        app,
        cookies,
        &format!("/item/{host}"),
        "comment_form",
        &to,
        pairs,
    )
    .await
}

/// Answer comment `parent` of `host` from its reply page.
async fn answer_to(
    app: &TestApp,
    cookies: &str,
    host: Uuid,
    parent: Uuid,
    pairs: &[(&str, &str)],
) -> Answer {
    let id = parent.to_string();
    let mut all = vec![("parent_id", id.as_str())];
    all.extend_from_slice(pairs);
    let from = format!("/comment/reply/{host}/{parent}");
    let to = format!("/api/v1/item/{host}/comments");
    submit(app, cookies, &from, "comment_form", &to, &all).await
}

/// Send `payload` as JSON
/// Send `payload` as JSON with the token of the front page.
async fn send_json(
    app: &TestApp,
    cookies: &str,
    method: &str,
    uri: &str,
    payload: &Value,
) -> Answer {
    let html = page(app, cookies, "/").await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta tag") + marker.len();
    let token = html[start..].split('"').next().unwrap();
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-CSRF-Token", token)
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::from(payload.to_string()))
        .unwrap();
    send(app, cookies, request).await
}

/// The comments of `host`, oldest first: the id, the type and the fields.
async fn stored(app: &TestApp, host: Uuid) -> Vec<(Uuid, String, Value)> {
    sqlx::query_as("SELECT id, type, fields FROM item WHERE host_id = $1 AND kind = 1 ORDER BY id")
        .bind(host)
        .fetch_all(&app.db)
        .await
        .expect("read the comments")
}

/// The `<article>` of comment `id` on `html`.
fn article(html: &str, id: Uuid) -> &str {
    let start = html
        .find(&format!("id=\"comment-{id}\""))
        .unwrap_or_else(|| panic!("comment {id} must be on the page:\n{html}"));
    let end = html[start..]
        .find("</article>")
        .map_or(html.len(), |at| start + at);
    &html[start..end]
}

// =============================================================================
// A comment type without fields of its own
// =============================================================================

/// `html` from the first `from` to the end of the first `to` after it.
fn part<'a>(html: &'a str, from: &str, to: &str) -> &'a str {
    let start = html
        .find(from)
        .unwrap_or_else(|| panic!("no {from} in {html}"));
    let end = html[start..]
        .find(to)
        .unwrap_or_else(|| panic!("no {to} after {from}"));
    &html[start..start + end + to.len()]
}

/// `html` with what differs from one run to the next written as a word: ids,
/// tokens, asset versions, times and the names a test makes up.
fn settled(html: &str, names: &[(&str, &str)]) -> String {
    let mut out = html.to_string();
    for (name, word) in names {
        out = out.replace(name, word);
    }
    for (pattern, word) in SETTLED.iter() {
        out = pattern.replace_all(&out, *word).into_owned();
    }
    out
}

/// What [`settled`] writes as a word. Made once: reading a pattern takes longer than
/// looking for it.
static SETTLED: LazyLock<Vec<(regex::Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r#"name="_token" value="[^"]*""#,
            r#"name="_token" value="TOKEN""#,
        ),
        (
            r#"name="_form_build_id" value="[^"]*""#,
            r#"name="_form_build_id" value="BUILD""#,
        ),
        (r"\?v=[0-9A-Za-z._-]+", "?v=VERSION"),
        (
            r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            "ID",
        ),
        (
            r#"(?s)<time([^>]*)datetime="[^"]*"([^>]*)>.*?</time>"#,
            "<time>WHEN</time>",
        ),
    ]
    .map(|(pattern, word)| (regex::Regex::new(pattern).unwrap(), word))
    .into()
});

/// Every page of a comment, for a type with no field of its own, is the HTML it
/// was before comment types had any, byte for byte: the fixtures under
/// `tests/fixtures/comment_html/` were written by the release before.
/// `UPDATE_COMMENT_HTML=1` writes them again, for a change that means to.
#[test]
fn a_comment_type_without_fields_gives_the_html_it_gave() {
    run_test(async {
        let app = shared_app().await;
        // The kernel's own type, and one like it that a content type names.
        let named = comment_type(app, &[]).await;
        for comments in [None, Some(named.as_str())] {
            let item_type = host_type(app, comments).await;
            let title = format!("bg11p10 host {}", suffix());
            let host = host_of(app, &item_type, &title).await;
            let (writer, cookies) = account(app, "bg11p10-plain", COMMENTER).await;
            let boss = administrator(app).await;
            let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
                .bind(writer)
                .fetch_one(&app.db)
                .await
                .unwrap();
            for body in ["First remark", "Second remark"] {
                let answer = say(app, &cookies, host, &[("subject", "Said"), ("body", body)]).await;
                assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
            }
            let first = stored(app, host).await[0].0;
            let reply = format!("/comment/reply/{host}/{first}");
            let answer = answer_to(app, &cookies, host, first, &[("body", "A reply")]).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);

            let nothing = [("subject", ""), ("body", "")];
            let refused = answer_to(app, &cookies, host, first, &nothing).await.html;
            let shown = [
                ("subject", "Mine"),
                ("body", "Before it is posted"),
                ("preview", "Preview"),
            ];
            let preview = answer_to(app, &cookies, host, first, &shown).await.html;
            let single = ("<div class=\"comment-page ", "</form>");
            let pages = [
                (
                    "thread",
                    page(app, &cookies, &format!("/item/{host}")).await,
                    ("<section class=\"comments\"", "comment-post.js"),
                ),
                (
                    "thread_anonymous",
                    page(app, "", &format!("/item/{host}")).await,
                    ("<section class=\"comments\"", "comment-post.js"),
                ),
                ("reply", page(app, &cookies, &reply).await, single),
                ("reply_refused", refused, single),
                ("reply_preview", preview, single),
                (
                    "edit",
                    page(app, &cookies, &format!("/comment/{first}/edit")).await,
                    single,
                ),
                (
                    "delete",
                    page(app, &boss, &format!("/comment/{first}/delete")).await,
                    single,
                ),
                (
                    "moderation",
                    page(app, &boss, &format!("/admin/content/comments/{first}/edit")).await,
                    ("<dl class=\"comment-meta\"", "</form>"),
                ),
            ];
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/comment_html");
            for (what, html, (from, to)) in pages {
                let got = settled(
                    part(&html, from, to),
                    &[(&title, "HOST"), (&name, "WRITER")],
                );
                let file = dir.join(format!("{what}.html"));
                if std::env::var_os("UPDATE_COMMENT_HTML").is_some() {
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(&file, &got).unwrap();
                }
                let before = std::fs::read_to_string(&file)
                    .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
                assert_eq!(got, before, "{what}, with comments of {comments:?}");
            }
        }
    });
}

// =============================================================================
// Write, check and show
// =============================================================================

/// The words of `html`, without its tags.
fn words(html: &str) -> String {
    let text = regex::Regex::new(r"(?s)<[^>]*>")
        .unwrap()
        .replace_all(html, " ")
        .into_owned();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `html` shows `value` right after the label `label`.
fn shows(html: &str, label: &str, value: &str) -> bool {
    // The stock look puts a colon after the label.
    let words = words(html);
    words.contains(&format!("{label} {value}")) || words.contains(&format!("{label}: {value}"))
}

/// Whether `form` marks the control `name` invalid and ties its message to it.
fn refused_beside(form: &str, name: &str) -> bool {
    // The public form and the admin form name the message's element differently.
    let tied = [format!("error-{name}"), format!("{name}-error")]
        .iter()
        .any(|error| {
            let described = format!(r#"aria-describedby="([^"]* )?{error}[ "]"#);
            let described = regex::Regex::new(&described).unwrap().is_match(form);
            described && form.contains(&format!("id=\"{error}\""))
        });
    tied && form.contains("aria-invalid=\"true\"")
}

/// The details of a 422: each field with its code.
fn codes(body: &Value) -> Vec<(String, String)> {
    body["details"]
        .as_array()
        .unwrap_or_else(|| panic!("a 422 lists its details: {body}"))
        .iter()
        .map(|d| {
            let of = |key: &str| d[key].as_str().unwrap_or_default().to_string();
            (of("field"), of("code"))
        })
        .collect()
}

/// An administrator makes a comment type, gives it a required whole number from
/// 1 to 5 and names it on a content type, all on the screens. The comment form
/// asks for it, refuses 6 beside it with everything typed kept, and saves 4,
/// which the thread and the API show.
#[test]
fn a_rating_added_in_the_admin_is_asked_checked_and_shown() {
    run_test(async {
        let app = shared_app().await;
        let boss = administrator(app).await;
        let comments = format!("bg11p10_c{}", suffix());
        forget_type(app, &comments);
        let host_name = host_type(app, None).await;

        // The type, made from the screen of the item types.
        let types = page(app, &boss, "/admin/structure/types").await;
        let add = "/admin/structure/types/add?kind=comment";
        assert!(
            types.replace("&#x2F;", "/").contains(add),
            "a link that adds a comment type: {types}"
        );
        let answer = submit(
            app,
            &boss,
            add,
            "content_type_form",
            "/admin/structure/types/add",
            &[
                ("kind", "comment"),
                ("label", "Review"),
                ("machine_name", &comments),
                ("description", "A review"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let types = page(app, &boss, "/admin/structure/types").await;
        assert!(types.contains(&format!("/admin/structure/types/{comments}/fields")));
        assert!(types.contains("Comment type"), "it is marked: {types}");
        let made = ItemType::find_by_type(&app.db, &comments)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(made.kind, "comment");

        // Its field, which may not be a file.
        let fields = format!("/admin/structure/types/{comments}/fields");
        let html = page(app, &boss, &fields).await;
        let form_id = format!("manage_fields_{comments}");
        let form = common::form_in(&html, &form_id).expect("the add field form");
        assert!(form.contains(r#"value="integer""#), "{form}");
        for kind in ["media", "page_builder"] {
            assert!(
                !form.contains(&format!(r#"value="{kind}""#)),
                "{kind}: {form}"
            );
        }
        let answer = submit(
            app,
            &boss,
            &fields,
            &form_id,
            &format!("{fields}/add"),
            &[
                ("label", "Rating"),
                ("name", "rating"),
                ("field_type", "integer"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let edit = format!("{fields}/rating/edit");
        // No comment is translated, so the choice is not there to make.
        let html = page(app, &boss, &edit).await;
        assert!(!html.contains("name=\"translated\""), "{html}");
        let answer = submit(
            app,
            &boss,
            &edit,
            "field_edit_form",
            &edit,
            &[
                ("label", "Rating"),
                ("required", "1"),
                ("cardinality", "1"),
                ("min", "1"),
                ("max", "5"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);

        // The content type that takes comments of it.
        let settings = format!("/admin/structure/types/{host_name}/edit");
        let html = page(app, &boss, &settings).await;
        let form = common::form_in(&html, "content_type_form").expect("the type form");
        assert!(form.contains(r#"name="comment_type""#), "{form}");
        assert!(form.contains(&format!(r#"value="{comments}""#)), "{form}");
        let answer = submit(
            app,
            &boss,
            &settings,
            "content_type_form",
            &settings,
            &[
                ("label", &host_name),
                ("title_label", "Title"),
                ("preview_mode", "optional"),
                ("comment_mode", "open"),
                ("comment_threading", "threaded"),
                ("comment_order", "oldest"),
                ("comment_per_page", "50"),
                ("comment_type", &comments),
                ("has_page", "1"),
                ("published_default", "1"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let saved = ItemType::find_by_type(&app.db, &host_name)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.settings["comment_type"], json!(comments));

        // The form asks for it, after the comment.
        let host = host_of(app, &host_name, "bg11p10 rated").await;
        let (_, cookies) = account(app, "bg11p10-rate", COMMENTER).await;
        let html = page(app, &cookies, &format!("/item/{host}")).await;
        let form = common::form_in(&html, "comment_form").expect("the comment form");
        let at = |needle: &str| {
            form.find(needle)
                .unwrap_or_else(|| panic!("no {needle} in {form}"))
        };
        assert!(at(r#"name="body""#) < at(r#"name="rating""#));
        assert!(at(r#"name="rating""#) < at(r#"name="op""#));
        assert!(form.contains(r#"<label for="rating""#), "{form}");

        // 6 is refused, with everything typed kept.
        let typed = [("subject", "Good"), ("body", "I liked it"), ("rating", "6")];
        let answer = say(app, &cookies, host, &typed).await;
        let form = common::form_in(&answer.html, "comment_form")
            .unwrap_or_else(|| panic!("the form again: {}", answer.html));
        assert!(refused_beside(form, "rating"), "{form}");
        for kept in [r#"value="Good""#, "I liked it", r#"value="6""#] {
            assert!(form.contains(kept), "{kept} is kept: {form}");
        }
        assert!(stored(app, host).await.is_empty(), "nothing is saved");
        // So is none at all, on a form that asks.
        let answer = say(app, &cookies, host, &[("body", "Unrated"), ("rating", "")]).await;
        let form = common::form_in(&answer.html, "comment_form").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        // A preview saves nothing, and shows what would be.
        let shown = [
            ("body", "I liked it"),
            ("rating", "5"),
            ("preview", "Preview"),
        ];
        let preview = say(app, &cookies, host, &shown).await.html;
        let start = preview.find("comment--preview").expect("a preview");
        assert!(shows(&preview[start..], "Rating", "5"), "{preview}");
        assert!(stored(app, host).await.is_empty());

        let answer = say(
            app,
            &cookies,
            host,
            &[("body", "I liked it"), ("rating", "4")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let comment = &stored(app, host).await[0];
        assert_eq!((&comment.1, &comment.2["rating"]), (&comments, &json!(4)));
        let html = page(app, "", &format!("/item/{host}")).await;
        assert!(shows(article(&html, comment.0), "Rating", "4"), "{html}");
        let listed = page(app, "", &format!("/api/v1/item/{host}/comments")).await;
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["data"][0]["fields"], json!({ "rating": 4 }));
        let one = page(app, "", &format!("/api/v1/comment/{}", comment.0)).await;
        let one: Value = serde_json::from_str(&one).unwrap();
        assert_eq!(one["fields"], json!({ "rating": 4 }));
    });
}

/// The edit form, the reply page and the moderation form show the field and
/// save it, and an edit that leaves alone the rating an older comment never had
/// still saves.
#[test]
fn the_other_forms_show_and_save_the_field() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 forms").await;
        let (writer, cookies) = account(app, "bg11p10-forms", COMMENTER).await;
        let boss = administrator(app).await;
        let answer = say(app, &cookies, host, &[("body", "Before ratings")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER);
        let old = stored(app, host).await[0].0;
        app.state
            .content_types()
            .replace(
                &comments,
                &comments,
                None,
                comment_settings(&[rating(true)]),
            )
            .await
            .expect("add the rating");

        // An edit of the older comment.
        let edit = format!("/comment/{old}/edit");
        let html = page(app, &cookies, &edit).await;
        assert!(html.contains(r#"name="rating""#), "{html}");
        let pairs = [("subject", ""), ("body", "Still unrated"), ("rating", "")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let fields = &stored(app, host).await[0].2;
        assert_eq!(fields["body"]["value"], "Still unrated");
        assert!(fields.get("rating").is_none_or(Value::is_null), "{fields}");
        // So does the moderator's.
        let moderate = format!("/admin/content/comments/{old}/edit");
        let pairs = [
            ("subject", ""),
            ("body", "Moderated"),
            ("rating", ""),
            ("status", "1"),
        ];
        let answer = submit(
            app,
            &boss,
            &moderate,
            "comment_edit_form",
            &moderate,
            &pairs,
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        // And one through the API that says nothing of it.
        let uri = format!("/api/v1/comment/{old}");
        let answer = send_json(app, &cookies, "PUT", &uri, &json!({ "body": "By the API" })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);

        // A wrong value is refused on each, with what was typed kept.
        let pairs = [("body", "Typed again"), ("rating", "9")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let form = common::form_in(&answer.html, "comment_edit").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        assert!(
            form.contains("Typed again") && form.contains(r#"value="9""#),
            "{form}"
        );
        let pairs = [("body", "Typed again"), ("rating", "9"), ("status", "1")];
        let answer = submit(
            app,
            &boss,
            &moderate,
            "comment_edit_form",
            &moderate,
            &pairs,
        )
        .await;
        let form = common::form_in(&answer.html, "comment_edit_form").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        assert!(
            form.contains("Typed again") && form.contains(r#"value="9""#),
            "{form}"
        );

        // A right one is saved, and shown when the form opens again.
        let pairs = [("body", "Rated"), ("rating", "2")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        assert_eq!(stored(app, host).await[0].2["rating"], json!(2));
        let html = page(app, &boss, &moderate).await;
        let form = common::form_in(&html, "comment_edit_form").unwrap();
        assert_eq!(common::input_value_in(form, "rating").as_deref(), Some("2"));
        let pairs = [("body", "Rated"), ("rating", "3"), ("status", "1")];
        let answer = submit(
            app,
            &boss,
            &moderate,
            "comment_edit_form",
            &moderate,
            &pairs,
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        assert_eq!(stored(app, host).await[0].2["rating"], json!(3));
        // The moderation list says what the comment holds. Asked for its author
        // alone: the comments of other tests can fill the first page.
        let author: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(writer)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let list = page(app, &boss, &format!("/admin/content/comments?q={author}")).await;
        assert!(list.contains("Rated"), "{list}");

        // A reply.
        let html = page(app, &cookies, &format!("/comment/reply/{host}/{old}")).await;
        assert!(html.contains(r#"name="rating""#), "{html}");
        assert!(shows(article(&html, old), "Rating", "3"), "{html}");
        let answer = answer_to(app, &cookies, host, old, &[("body", "No"), ("rating", "0")]).await;
        let form = common::form_in(&answer.html, "comment_form").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        assert_eq!(
            common::input_value_in(form, "parent_id"),
            Some(old.to_string()),
            "still a reply"
        );
        let answer = answer_to(
            app,
            &cookies,
            host,
            old,
            &[("body", "Yes"), ("rating", "1")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let reply = &stored(app, host).await[1];
        assert_eq!(reply.2["rating"], json!(1));
        assert_eq!(reply.2["parent"], json!(old));

        // What a comment leaves behind when its author goes holds nothing said.
        assert!(
            Box::pin(trovato_kernel::models::User::delete(&app.db, writer))
                .await
                .expect("erase the account")
        );
        let left = stored(app, host).await;
        assert_eq!(
            left.len(),
            1,
            "the reply went, what it answered stays: {left:?}"
        );
        assert_eq!(left[0].2["tombstone"], json!(true));
        assert!(left[0].2.get("rating").is_none(), "{left:?}");
    });
}

/// The JSON API takes the fields under `fields`, and refuses what the form
/// refuses with the same codes an item is refused with.
#[test]
fn the_api_takes_and_refuses_the_same_values() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[rating(true), text("place", "Place")]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 api").await;
        let (_, cookies) = account(app, "bg11p10-api", COMMENTER).await;
        let uri = format!("/api/v1/item/{host}/comments");
        let post = async |payload: Value| send_json(app, &cookies, "POST", &uri, &payload).await;

        for (payload, code) in [
            (json!({ "body": "x", "fields": { "rating": 6 } }), "max"),
            (json!({ "body": "x", "fields": { "rating": 0 } }), "min"),
            (json!({ "body": "x" }), "required"),
        ] {
            let answer = post(payload.clone()).await;
            assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
            let expected = ("rating".to_string(), code.to_string());
            assert!(codes(&answer.json()).contains(&expected), "{}", answer.html);
        }
        // A name that is no field, and what the kernel keeps for itself.
        for fields in [
            json!({ "rating": 3, "nothing": 1 }),
            json!({ "rating": 3, "tombstone": true }),
            json!({ "rating": 3, "parent": Uuid::now_v7() }),
            json!({ "rating": 3, "body": { "value": "other", "format": "full_html" } }),
        ] {
            let answer = post(json!({ "body": "kept", "fields": fields })).await;
            assert!(
                answer.status.is_client_error(),
                "{fields}: {} {}",
                answer.status,
                answer.html
            );
        }
        assert!(stored(app, host).await.is_empty());

        let answer = post(json!({ "body": "x", "fields": { "rating": 5, "place": "Rome" } })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let made = answer.json();
        let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(made["fields"], json!({ "rating": 5, "place": "Rome" }));
        for key in [
            "item_id",
            "parent_id",
            "author_id",
            "body",
            "body_html",
            "created",
            "changed",
        ] {
            assert!(made.get(key).is_some(), "{key} stays: {made}");
        }
        // An edit names what changes, and nothing else does.
        let one = format!("/api/v1/comment/{id}");
        let change = json!({ "body": "y", "fields": { "rating": 2 } });
        let answer = send_json(app, &cookies, "PUT", &one, &change).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert_eq!(
            answer.json()["fields"],
            json!({ "rating": 2, "place": "Rome" })
        );
        let change = json!({ "body": "y", "fields": { "rating": 7 } });
        let answer = send_json(app, &cookies, "PUT", &one, &change).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            codes(&answer.json()),
            [("rating".to_string(), "max".to_string())]
        );
        let change = json!({ "body": "y", "fields": { "tombstone": true } });
        let answer = send_json(app, &cookies, "PUT", &one, &change).await;
        assert!(answer.status.is_client_error(), "{}", answer.html);
        assert_eq!(stored(app, host).await[0].2["rating"], json!(2));

        // A comment of a type without fields has no `fields`.
        let plain = host_of(app, &host_type(app, None).await, "bg11p10 plain").await;
        let uri = format!("/api/v1/item/{plain}/comments");
        let answer = send_json(app, &cookies, "POST", &uri, &json!({ "body": "x" })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert!(answer.json().get("fields").is_none(), "{}", answer.html);
        let uri = format!("/api/v1/item/{plain}/comments");
        let refused = json!({ "body": "x", "fields": { "rating": 1 } });
        let answer = send_json(app, &cookies, "POST", &uri, &refused).await;
        assert!(answer.status.is_client_error(), "{}", answer.html);
    });
}

// =============================================================================
// Plugins
// =============================================================================

const PLUGIN: &str = "test_comment_taps";

/// An app that runs the fixture plugin alone, which records each comment tap.
fn recording_app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let dir = DIR
            .get_or_init(|| {
                let dir = tempfile::tempdir().unwrap();
                let source = common::project_root().join("plugins").join(PLUGIN);
                let target = dir.path().join(PLUGIN);
                std::fs::create_dir_all(&target).unwrap();
                for file in [format!("{PLUGIN}.info.toml"), format!("{PLUGIN}.wasm")] {
                    std::fs::copy(source.join(&file), target.join(&file)).unwrap_or_else(|e| {
                        panic!("copy {file}: {e} (build it: ./scripts/ci-build-plugins.sh)")
                    });
                }
                dir
            })
            .path()
            .to_path_buf();
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::boot_with_plugins_enabled(
                &[PLUGIN],
                move |config| config.plugins_dirs = vec![dir],
            ))
        })
        .join()
        .expect("app init thread panicked")
    })
}

/// The three comment taps carry the fields under `fields`, with every key they
/// had before unchanged, and the fields of a comment without any are not
/// spoken of.
#[test]
fn the_comment_taps_carry_the_fields() {
    run_test(async {
        let app = recording_app();
        let comments = comment_type(app, &[rating(true), text("mood", "Mood")]).await;
        let limits = trovato_kernel::content::field_limits::FieldLimits {
            view: true,
            edit: false,
        };
        app.state
            .content_types()
            .set_field_limits(&comments, &[("mood".to_string(), limits)])
            .await
            .expect("limit the mood");
        let (_, cookies) = account(app, "bg11p10-taps", COMMENTER).await;
        for (comments, rated) in [(Some(comments.as_str()), true), (None, false)] {
            let host_name = host_type(app, comments).await;
            let host = host_of(app, &host_name, "bg11p10 taps").await;
            let uri = format!("/api/v1/item/{host}/comments");
            let mut payload = json!({ "body": "said" });
            if rated {
                payload["fields"] = json!({ "rating": 4 });
            }
            let answer = send_json(app, &cookies, "POST", &uri, &payload).await;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            let id: Uuid = answer.json()["id"].as_str().unwrap().parse().unwrap();
            let key = format!("plugin.{PLUGIN}.c.{}", id.simple());
            let (pool, owned) = (app.db.clone(), key.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(owned)
                    .execute(&pool)
                    .await;
            });
            if rated {
                payload["fields"] = json!({ "rating": 1 });
            }
            let one = format!("/api/v1/comment/{id}");
            let answer = send_json(app, &cookies, "PUT", &one, &payload).await;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            app.state
                .items()
                .delete_comment(id, &admin())
                .await
                .unwrap();

            let calls = match trovato_kernel::models::SiteConfig::get(&app.db, &key)
                .await
                .unwrap()
            {
                Some(Value::String(raw)) => serde_json::from_str(&raw).unwrap(),
                Some(Value::Array(calls)) => calls,
                other => panic!("nothing recorded: {other:?}"),
            };
            let taps: Vec<&str> = calls.iter().map(|c| c["tap"].as_str().unwrap()).collect();
            assert_eq!(taps, ["insert", "update", "delete"]);
            for (call, value) in calls.iter().zip([4, 1, 1]) {
                let payload = call["payload"].as_object().unwrap();
                let expected = rated.then(|| json!({ "rating": value }));
                assert_eq!(payload.get("fields"), expected.as_ref(), "{call}");
                // Those everybody is shown: not the one limited to some roles.
                let public = rated.then(|| json!({ "rating": value }));
                assert_eq!(payload.get("public_fields"), public.as_ref(), "{call}");
                let mut keys: Vec<&str> = payload
                    .keys()
                    .map(String::as_str)
                    .filter(|k| !["fields", "public_fields"].contains(k))
                    .collect();
                keys.sort_unstable();
                assert_eq!(
                    keys,
                    [
                        "author_id",
                        "body",
                        "body_format",
                        "changed",
                        "created",
                        "depth",
                        "id",
                        "item_id",
                        "parent_id",
                        "status",
                        "subject",
                        "tombstone"
                    ]
                );
                assert_eq!(payload["body"], "said");
            }
        }
    });
}

// =============================================================================
// Who may see and write a field
// =============================================================================

/// The secret a test looks for: no page or answer of a viewer without the
/// permission may hold it.
struct Secret {
    comments: String,
    host_name: String,
    host: Uuid,
    /// The comment holding [`Secret::word`].
    comment: Uuid,
    /// The comment holding another word, posted later.
    other: Uuid,
    word: String,
    /// An account that may see the field, and one that may not.
    reader: (Uuid, String),
    outsider: (Uuid, String),
}

/// Two comments with a line of text only a role may see and write, on an item
/// everybody reads.
async fn secret(app: &TestApp) -> Secret {
    secret_in(app, "mood").await
}

/// [`secret`], in the field `field`.
async fn secret_in(app: &TestApp, field: &str) -> Secret {
    use trovato_kernel::content::field_limits::{FieldLimits, permission};
    let comments = comment_type(app, &[text(field, "Mood")]).await;
    app.state
        .content_types()
        .set_field_limits(
            &comments,
            &[(
                field.to_string(),
                FieldLimits {
                    view: true,
                    edit: true,
                },
            )],
        )
        .await
        .expect("limit the field");
    let host_name = host_type(app, Some(&comments)).await;
    let host = host_of(app, &host_name, "bg11p10 secret").await;
    let mut held = COMMENTER.to_vec();
    let grants = ["view", "edit"].map(|op| permission(op, &comments, field));
    held.extend(grants.iter().map(String::as_str));
    let reader = account(app, "bg11p10-see", &held).await;
    let outsider = account(app, "bg11p10-not", COMMENTER).await;
    let word = format!("aaa{}", suffix());
    for value in [word.clone(), format!("zzz{}", suffix())] {
        let answer = say(app, &reader.1, host, &[("body", "I feel"), (field, &value)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
    }
    let kept = stored(app, host).await;
    assert_eq!(kept[0].2[field], json!(word), "{kept:?}");
    Secret {
        comments,
        host_name,
        host,
        comment: kept[0].0,
        other: kept[1].0,
        word,
        reader,
        outsider,
    }
}

/// A field limited to a role is on no page and in no answer of another viewer,
/// whoever opened the page before them, and what they post for it is ignored.
#[test]
fn a_limited_field_is_kept_from_other_viewers() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let shared = [
            format!("/item/{}", s.host),
            format!("/api/v1/item/{}/comments", s.host),
            format!("/api/v1/comment/{}", s.comment),
        ];
        // Who may see it opens each first, so a page kept for them would show.
        for _ in 0..2 {
            for uri in &shared {
                let html = page(app, &s.reader.1, uri).await;
                assert!(html.contains(&s.word), "{uri}: {html}");
                for cookies in [&s.outsider.1, ""] {
                    let html = page(app, cookies, uri).await;
                    assert!(!html.contains(&s.word), "{uri}: {html}");
                    assert!(!html.contains("Mood"), "{uri}: {html}");
                }
            }
        }
        let reply = format!("/comment/reply/{}/{}", s.host, s.comment);
        assert!(page(app, &s.reader.1, &reply).await.contains(&s.word));
        let html = page(app, &s.outsider.1, &reply).await;
        assert!(!html.contains(&s.word) && !html.contains("mood"), "{html}");

        // What an outsider posts for it is ignored, by the form.
        let answer = say(
            app,
            &s.outsider.1,
            s.host,
            &[("body", "Me too"), ("mood", "forged")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let made = stored(app, s.host).await.pop().unwrap();
        assert_ne!(made.0, s.other);
        assert!(made.2.get("mood").is_none_or(Value::is_null), "{made:?}");
        // The value somebody else wrote stays through their edit of the rest.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(made.0)
            .bind(json!({ "mood": s.word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(made.0);
        let edit = format!("/comment/{}/edit", made.0);
        let html = page(app, &s.outsider.1, &edit).await;
        assert!(!html.contains(&s.word) && !html.contains("mood"), "{html}");
        let pairs = [("body", "Me neither"), ("mood", "forged")];
        let answer = submit(app, &s.outsider.1, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let one = format!("/api/v1/comment/{}", made.0);
        let change = json!({ "body": "Nor me" });
        let answer = send_json(app, &s.outsider.1, "PUT", &one, &change).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert!(!answer.html.contains(&s.word), "{}", answer.html);
        let change = json!({ "body": "Forged", "fields": { "mood": "forged" } });
        let answer = send_json(app, &s.outsider.1, "PUT", &one, &change).await;
        assert!(!answer.html.contains(&s.word), "{}", answer.html);
        let kept = stored(app, s.host).await.pop().unwrap().2;
        assert_eq!(kept["mood"], json!(s.word), "{kept}");
    });
}

/// Register `definition` as a gather, removed with the test; its id.
async fn gather(app: &'static TestApp, definition: Value) -> String {
    let id = format!("bg11p10_{}", suffix());
    let query = serde_json::from_value(json!({
        "query_id": id, "label": "BG11p10", "definition": definition,
        "display": { "format": "table", "items_per_page": 10, "pager": { "enabled": true,
                     "style": "full", "show_count": true } },
        "plugin": "core"
    }))
    .expect("a gather");
    let owned = id.clone();
    defer_cleanup(move || async move {
        let _ = app.state.gather().delete_query(&owned).await;
    });
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register the gather");
    id
}

/// A gather of comments gives no value of a limited field, and neither its
/// filters, its order, its total nor the values a filter offers say what it
/// holds, whether or not the gather names the comment type and whether it lists
/// the comments or joins them.
#[test]
fn a_gather_tells_nothing_of_a_limited_field() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let exposed = json!({ "field": "fields.mood", "operator": "contains", "value": null,
                              "exposed": true });
        for typed in [true, false] {
            let mut listed = json!({
                "base_table": "item", "kinds": ["comment"],
                "filters": [on_host, exposed],
                "sorts": [{ "field": "fields.mood", "direction": "desc" }]
            });
            if typed {
                listed["item_type"] = json!(s.comments);
            }
            let whole = gather(app, listed.clone()).await;
            listed["fields"] = json!([{ "field_name": "id" }, { "field_name": "fields.mood",
                                       "label": "mood" }]);
            let picked = gather(app, listed.clone()).await;
            for id in [&whole, &picked] {
                let run = format!("/api/v1/query/{id}/execute");
                let asked = format!("{run}?fields.mood={}", s.word);
                let html = page(app, &s.reader.1, &run).await;
                assert!(
                    html.contains(&s.word),
                    "who may see it does, {typed}: {html}"
                );
                let found: Value =
                    serde_json::from_str(&page(app, &s.reader.1, &asked).await).unwrap();
                assert_eq!(found["total"], json!(1), "{typed}: {found}");
                for cookies in [&s.outsider.1, ""] {
                    let all = page(app, cookies, &run).await;
                    assert!(!all.contains(&s.word), "{typed}: {all}");
                    let listed: Value = serde_json::from_str(&all).unwrap();
                    assert_eq!(listed["total"], json!(2), "both are listed, {typed}");
                    let guess = page(app, cookies, &asked).await;
                    assert!(!guess.contains(&s.word), "{typed}: {guess}");
                    let miss = page(app, cookies, &format!("{run}?fields.mood=qqqq")).await;
                    let total = |answer: &str| {
                        serde_json::from_str::<Value>(answer).unwrap()["total"].clone()
                    };
                    assert_eq!(
                        total(&guess),
                        total(&miss),
                        "a guess tells nothing, {typed}"
                    );
                    let html = page(app, cookies, &format!("/gather/{id}")).await;
                    assert!(!html.contains(&s.word), "{typed}: {html}");
                }
            }

            // The values the filter offers.
            let mut offered = listed.clone();
            offered["filters"][1] = json!({
                "field": "fields.mood", "operator": "equals", "value": null, "exposed": true,
                "widget": { "type": "dynamic_options", "source_field": "fields.mood" }
            });
            let id = gather(app, offered).await;
            for cookies in [&s.outsider.1, ""] {
                let html = page(app, cookies, &format!("/gather/{id}")).await;
                assert!(!html.contains(&s.word), "{typed}: {html}");
            }
        }

        // The comments joined to the item they are on.
        let relation = json!([{ "name": "said", "target_table": "item", "join_type": "inner",
                                "local_field": "id", "foreign_field": "host_id" }]);
        let mut joined = json!({
            "base_table": "item", "item_type": s.host_name,
            "relationships": relation,
            "fields": [{ "field_name": "id" },
                       { "field_name": "fields.mood", "table_alias": "said", "label": "mood" }],
        });
        let shown = gather(app, joined.clone()).await;
        joined["fields"] = json!([{ "field_name": "id" },
            { "field_name": "fields", "table_alias": "said", "label": "everything" }]);
        let all = gather(app, joined.clone()).await;
        joined["fields"] = json!([{ "field_name": "id" }]);
        joined["filters"] = json!([{ "field": "fields.mood", "table_alias": "said",
                                     "operator": "contains", "value": null, "exposed": true }]);
        let chosen = gather(app, joined).await;
        for cookies in [&s.outsider.1, ""] {
            for id in [&shown, &all] {
                let html = page(app, cookies, &format!("/api/v1/query/{id}/execute")).await;
                assert!(!html.contains(&s.word), "{html}");
            }
            let total = async |value: &str| {
                let run = format!("/api/v1/query/{chosen}/execute?fields.mood={value}");
                let answer = page(app, cookies, &run).await;
                serde_json::from_str::<Value>(&answer).unwrap()["total"].clone()
            };
            assert_eq!(
                total(&s.word).await,
                total("qqqq").await,
                "a guess tells nothing"
            );
        }
    });
}

/// Whatever the comments hold in a field the viewer may not see, a gather gives
/// them the same rows in the same order, with the same total and the same
/// values to choose from: the two comments change values, and nothing they read
/// changes, while who may see the field reads something else. The field is named
/// as a filter, an order and a join name it, with `fields.` before it and, for
/// the operators that take it so, without.
#[test]
fn a_gather_answers_the_same_whatever_a_limited_field_holds() {
    run_test(async {
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let s = secret_in(app, &mood).await;
        let (one, two) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());
        // As a list of one, which a tag operator reads too.
        let hold = async |first: &str, second: &str| {
            for (id, value) in [(s.comment, first), (s.other, second)] {
                sqlx::query(
                    "UPDATE item SET fields = jsonb_set(fields, ARRAY[$3], jsonb_build_array($2::text)) \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(value)
                .bind(&mood)
                .execute(&app.db)
                .await
                .unwrap();
                app.state.items().invalidate(id);
            }
        };
        hold(&one, &two).await;

        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let newest = json!([{ "field": "created", "direction": "desc" }]);
        let mut cases: Vec<(String, Value, String)> = Vec::new();
        let filter = |field: &str, operator: Value, value: Value, exposed: bool| json!({ "field": field, "operator": operator, "value": value, "exposed": exposed });
        for typed in [true, false] {
            let mut listed = json!({
                "base_table": "item", "kinds": ["comment"], "filters": [on_host],
                "sorts": newest,
                "fields": [{ "field_name": "id" }]
            });
            if typed {
                listed["item_type"] = json!(s.comments);
            }
            let mut case = |what: &str, change: Value, asked: &str| {
                let mut definition = listed.clone();
                for (key, value) in change.as_object().unwrap() {
                    definition[key] = value.clone();
                }
                cases.push((
                    format!("{what}, typed {typed}"),
                    definition,
                    asked.to_string(),
                ));
            };
            for (field, operator) in [
                (format!("fields.{mood}"), json!("contains")),
                (format!("fields.{mood}"), json!("has_tag")),
                (mood.clone(), json!("has_tag")),
                (mood.clone(), json!("has_any_tag")),
                (mood.clone(), json!("has_tag_or_descendants")),
                (mood.clone(), json!({ "custom": "jsonb_array_contains" })),
                (
                    format!("fields.{mood}"),
                    json!({ "custom": "jsonb_array_contains" }),
                ),
            ] {
                let what = format!("{field} {operator}");
                let own = filter(&field, operator.clone(), json!(one), false);
                case(
                    &format!("own {what}"),
                    json!({ "filters": [on_host, own] }),
                    "",
                );
                let grouped =
                    json!({ "filter_groups": [{ "conjunction": "or", "filters": [own] }] });
                case(&format!("grouped {what}"), grouped, "");
                let asked = filter(&field, operator, Value::Null, true);
                case(
                    &format!("asked {what}"),
                    json!({ "filters": [on_host, asked] }),
                    &format!("?{field}={one}"),
                );
            }
            // (A listing of every type has no order by all the fields where any
            // type hides one, another test's included.)
            for field in [format!("fields.{mood}"), "fields".to_string()] {
                if field == "fields" && !typed {
                    continue;
                }
                let sorts = json!([{ "field": field, "direction": "asc" }]);
                case(
                    &format!("ordered by {field}"),
                    json!({ "sorts": sorts }),
                    "",
                );
            }
        }
        let path = format!("fields.{mood}");
        let related = |relation: Value, more: Value| {
            let mut definition = json!({
                "base_table": "item", "item_type": s.host_name, "sorts": newest,
                "filters": [{ "field": "id", "operator": "equals", "value": s.host }],
                "relationships": [{ "name": "_n", "target_table": "item", "join_type": "inner",
                                    "local_field": "id", "foreign_field": "host_id" }],
                "fields": [{ "field_name": "id" }, { "field_name": "comment_count" },
                           { "field_name": "id", "table_alias": "_n", "label": "said" }]
            });
            for (key, value) in relation.as_object().unwrap() {
                definition["relationships"][0][key] = value.clone();
            }
            for (key, value) in more.as_object().unwrap() {
                definition[key] = value.clone();
            }
            definition
        };
        let chosen = json!({ "field": path, "operator": "contains", "value": one });
        let mut of_said = chosen.clone();
        of_said["table_alias"] = json!("_n");
        cases.push((
            "joined, chosen".to_string(),
            related(json!({}), json!({ "filters": [of_said] })),
            String::new(),
        ));
        cases.push((
            "joined, ordered".to_string(),
            related(
                json!({}),
                json!({ "sorts": [{ "field": path, "table_alias": "_n",
                                    "direction": "asc" }] }),
            ),
            String::new(),
        ));
        for join_type in ["inner", "left", "right"] {
            cases.push((
                format!("{join_type} joined on a condition"),
                related(
                    json!({ "join_type": join_type, "conditions": [chosen] }),
                    json!({}),
                ),
                String::new(),
            ));
        }

        // Items by whether the comment holds the word, which it does before and
        // the other one after.
        let that = json!({ "field": "id", "operator": "equals", "value": s.comment });
        for operator in ["exists", "not_exists"] {
            cases.push((
                operator.to_string(),
                related(
                    json!({ "mode": "exists", "conditions": [that, chosen] }),
                    json!({
                        "fields": [{ "field_name": "id" }],
                        "filters": [
                            { "field": "id", "operator": "equals", "value": s.host },
                            { "field": "_n", "operator": operator, "value": null }
                        ]
                    }),
                ),
                String::new(),
            ));
        }

        let mut told = Vec::new();
        for (what, definition, asked) in &cases {
            let id = gather(app, definition.clone()).await;
            told.push((what, format!("/api/v1/query/{id}/execute{asked}")));
        }
        let read = async |cookies: &str| {
            let mut answers = Vec::new();
            for (_, uri) in &told {
                let answer = get(app, cookies, uri).await;
                assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.html);
                let answer: Value = serde_json::from_str(&answer.html).unwrap();
                assert!(answer["data"].is_array(), "{answer}");
                answers.push(json!([answer["data"], answer["total"]]));
            }
            answers
        };
        let all = async || {
            let (reader, outsider) = (&s.reader.1, &s.outsider.1);
            let (reader, outsider, visitor) = tokio::join!(read(reader), read(outsider), read(""));
            [reader, outsider, visitor]
        };
        let before = all().await;
        hold(&two, &one).await;
        for (viewer, after) in all().await.into_iter().enumerate() {
            for (n, (what, _)) in told.iter().enumerate() {
                let same = before[viewer][n] == after[n];
                assert_eq!(
                    same,
                    viewer > 0,
                    "{what}, viewer {viewer}: {} then {}",
                    before[viewer][n],
                    after[n]
                );
            }
        }
    });
}

/// A plugin's gather over a table of its own, joined to the comments, gives no
/// comment of a type that hides from the viewer a field it reads: not in a
/// `RIGHT` join either, which keeps the rows its condition refuses.
#[test]
fn a_plugins_own_table_joins_no_hidden_field() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let table = format!("bg11p10_{}", suffix());
        let (db, owned) = (app.db.clone(), table.clone());
        defer_cleanup(move || async move {
            let drop = format!("DROP TABLE IF EXISTS {owned}");
            let _ = sqlx::query(sqlx::AssertSqlSafe(drop)).execute(&db).await;
        });
        for sql in [
            format!("CREATE TABLE {table} (id uuid, about uuid)"),
            format!(
                "INSERT INTO {table} VALUES (gen_random_uuid(), '{}')",
                s.comment
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .unwrap();
        }
        let ask = async |viewer: Option<UserContext>, join: &str, field: &str| {
            let definition = serde_json::from_value(json!({
                "base_table": table, "stage_aware": false,
                "relationships": [{ "name": "said", "target_table": "item", "join_type": join,
                                    "local_field": "about", "foreign_field": "id" }],
                "filters": [{ "field": "host_id", "table_alias": "said", "operator": "equals",
                              "value": s.host }],
                "fields": [{ "field_name": field, "table_alias": "said", "label": "told" }]
            }))
            .unwrap();
            let context = trovato_kernel::gather::QueryContext {
                viewer,
                ..Default::default()
            };
            let scope = trovato_kernel::gather::PluginScope {
                own_base: true,
                own_tables: vec![table.clone()],
            };
            let live = [trovato_kernel::models::stage::LIVE_STAGE_ID];
            let answer = app
                .state
                .gather()
                .execute_for_plugin(&definition, 1, 50, &live, &context, &scope)
                .await
                .expect("the plugin's gather");
            (answer.total, json!(answer.items).to_string())
        };
        let outsider = || {
            let held = COMMENTER.iter().map(|p| (*p).to_string()).collect();
            Some(UserContext::authenticated(s.outsider.0, held))
        };
        // A right join gives every comment on the item, an inner one the row's.
        for (join, comments) in [("inner", 1), ("right", 2)] {
            let (total, told) = ask(Some(admin()), join, "fields.mood").await;
            assert_eq!(total, comments, "{join}: {told}");
            assert!(told.contains(&s.word), "{join}: {told}");
            for viewer in [outsider(), Some(UserContext::anonymous()), None] {
                let (total, told) = ask(viewer.clone(), join, "fields.mood").await;
                assert_eq!(
                    (total, told.contains(&s.word)),
                    (0, false),
                    "{join}: {told}"
                );
                // What reads no hidden field finds them.
                assert_eq!(ask(viewer, join, "fields.body").await.0, comments, "{join}");
            }
        }
    });
}

/// No tool, item route or translation gives the fields of a comment, limited or
/// not, past the comment's own pages.
#[test]
fn no_other_door_opens_onto_a_comments_field() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let raw = common::tool_token(app, s.outsider.0).await;
        for (tool, input) in [
            ("item_get", json!({ "id": s.comment })),
            ("item_list", json!({ "type": s.comments })),
            ("search_query", json!({ "query": s.word })),
            ("gather_list", json!({})),
        ] {
            let (_, body) = common::call_tool(app, &raw, tool, input).await;
            assert!(!body.to_string().contains(&s.word), "{tool}: {body}");
        }
        let id = s.comment;
        for uri in [
            format!("/item/{id}"),
            format!("/api/v1/item/{id}"),
            format!("/item/{id}/revisions"),
            format!("/item/{id}/translate"),
            format!("/item/{id}/translate/fr"),
            format!("/fr/item/{id}"),
            format!("/api/v1/item/{id}/translations"),
            format!("/api/v1/item/{id}/translations/fr"),
        ] {
            let mut answer = get(app, &s.outsider.1, &uri).await;
            if answer.status.is_redirection() {
                let to = answer.location.clone();
                answer = get(app, &s.outsider.1, &to).await;
            }
            assert!(!answer.html.contains(&s.word), "{uri}: {}", answer.html);
        }
        // The search page repeats the words asked for, as often as it does those
        // of a search that nothing answers.
        let nothing = format!("nnn{}", suffix());
        for cookies in [&s.outsider.1, "", &s.reader.1] {
            let mut said = Vec::new();
            for word in [&s.word, &nothing] {
                let html = page(app, cookies, &format!("/search?q={word}")).await;
                said.push(html.matches(word.as_str()).count());
            }
            assert_eq!(said[0], said[1], "/search shows the value");
        }
        // Nobody translates a comment, so no translation holds the value.
        let refused = app
            .state
            .items()
            .save_translation(
                s.comment,
                "fr",
                "Titre",
                &json!({ "mood": "traduit" }),
                &admin(),
            )
            .await;
        assert!(refused.is_err(), "a comment is not translated");
    });
}

// =============================================================================
// One type for each content type
// =============================================================================

/// Two content types whose comments are of two types show each their own
/// fields; naming another type changes the comments written from then on, and
/// the older ones stay as they are, readable and editable, in the same thread.
#[test]
fn each_content_type_has_its_own_comment_fields() {
    run_test(async {
        let app = shared_app().await;
        let rated = comment_type(app, &[rating(true)]).await;
        let placed = comment_type(app, &[text("place", "Place")]).await;
        let (first, second) = (
            host_type(app, Some(&rated)).await,
            host_type(app, Some(&placed)).await,
        );
        let one = host_of(app, &first, "bg11p10 one").await;
        let two = host_of(app, &second, "bg11p10 two").await;
        let (_, cookies) = account(app, "bg11p10-two", COMMENTER).await;
        for (host, has, not) in [(one, "rating", "place"), (two, "place", "rating")] {
            let html = page(app, &cookies, &format!("/item/{host}")).await;
            let form = common::form_in(&html, "comment_form").expect("the form");
            assert!(form.contains(&format!(r#"name="{has}""#)), "{form}");
            assert!(!form.contains(&format!(r#"name="{not}""#)), "{form}");
        }
        let answer = say(app, &cookies, one, &[("body", "Rated"), ("rating", "4")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let old = stored(app, one).await[0].0;

        let settings = json!({ "fields": [], "comment_mode": "open", "comment_type": placed });
        app.state
            .content_types()
            .replace(&first, &first, None, settings)
            .await
            .expect("name the other type");
        // A reply takes the type of the item now, not of what it answers.
        let answer = answer_to(
            app,
            &cookies,
            one,
            old,
            &[("body", "Placed"), ("place", "Oslo")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let kept = stored(app, one).await;
        assert_eq!((&kept[0].1, &kept[0].2["rating"]), (&rated, &json!(4)));
        assert_eq!((&kept[1].1, &kept[1].2["place"]), (&placed, &json!("Oslo")));
        let html = page(app, "", &format!("/item/{one}")).await;
        assert!(shows(article(&html, kept[0].0), "Rating", "4"), "{html}");
        assert!(shows(article(&html, kept[1].0), "Place", "Oslo"), "{html}");
        // The older one is edited as the type it is of.
        let edit = format!("/comment/{old}/edit");
        let pairs = [("body", "Rated again"), ("rating", "5")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let kept = &stored(app, one).await[0];
        assert_eq!((&kept.1, &kept.2["rating"]), (&rated, &json!(5)));
    });
}

/// A content type names a comment type there is: a name of nothing, and one of
/// a type that is not a comment's, is refused where it is saved.
#[test]
fn a_name_that_is_no_comment_type_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let host_name = host_type(app, None).await;
        let other = host_type(app, None).await;
        let types = app.state.content_types();
        for wrong in ["bg11p10_nothing", other.as_str(), "", "Not A Name"] {
            let settings = json!({ "fields": [], "comment_type": wrong });
            let refused = types.replace(&host_name, &host_name, None, settings).await;
            if wrong.is_empty() {
                continue;
            }
            let said = format!("{:#}", refused.expect_err(wrong));
            assert!(
                said.contains(wrong) && said.contains("comment type"),
                "{said}"
            );
        }
        types
            .replace(
                &host_name,
                &host_name,
                None,
                json!({ "fields": [], "comment_type": "comment" }),
            )
            .await
            .expect("the kernel's own type");
    });
}

/// A field of a comment type has no name the comment form uses for itself, and
/// is not of a kind that holds files.
#[test]
fn a_field_a_comment_cannot_have_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[]).await;
        let types = app.state.content_types();
        for (name, kind) in [
            ("parent_id", "text"),
            ("status", "text"),
            ("subject", "text"),
            ("op", "text"),
            ("preview", "text"),
            ("body", "text"),
            ("tombstone", "boolean"),
            ("picture", "media"),
            ("attached", "file"),
        ] {
            let made = types
                .add_field_in_category(&comments, name, "A field", kind, None)
                .await;
            assert!(made.is_err(), "{name} of {kind} is refused");
        }
        types
            .add_field_in_category(&comments, "place", "Place", "text", None)
            .await
            .expect("another one is not");
    });
}

// =============================================================================
// Configuration, and the cost of a page
// =============================================================================

/// A comment type, its fields and the content type that names it go out in a
/// config export and into a clean site, and come out of that one the same.
#[test]
fn a_comment_type_survives_an_export_and_an_import() {
    run_test(async {
        use trovato_kernel::config_storage::DirectConfigStorage;
        use trovato_kernel::config_storage::yaml::{export_config, import_config};
        let (from, to) = tokio::join!(
            common::migrated_db::migrated_scratch_file_copy("bg11p10_from"),
            common::migrated_db::migrated_scratch_file_copy("bg11p10_to"),
        );
        let (first, second) = (from.pool().clone(), to.pool().clone());
        for (name, kind, settings) in [
            ("review", "comment", comment_settings(&[rating(true)])),
            (
                "book",
                "content",
                json!({ "fields": [], "comment_type": "review" }),
            ),
        ] {
            ItemType::upsert(
                &first,
                CreateItemType {
                    type_name: name.to_string(),
                    label: name.to_string(),
                    description: None,
                    has_title: Some(true),
                    title_label: Some("Subject".to_string()),
                    plugin: "core".to_string(),
                    settings: Some(settings),
                    kind: kind.to_string(),
                },
            )
            .await
            .expect("store the type");
        }
        // The kernel's own comment type has a field too.
        let own = comment_settings(&[text("place", "Place")]);
        sqlx::query("UPDATE item_type SET settings = $1 WHERE type = 'comment'")
            .bind(&own)
            .execute(&first)
            .await
            .unwrap();
        let (out, again) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let storage = DirectConfigStorage::new(first.clone());
        export_config(&storage, &first, out.path(), false)
            .await
            .expect("export");
        let storage = DirectConfigStorage::new(second.clone());
        import_config(&storage, &second, out.path(), false)
            .await
            .expect("import into a clean site");
        export_config(&storage, &second, again.path(), false)
            .await
            .expect("export again");
        let read = async |pool: &sqlx::PgPool, name: &str| -> (String, Value) {
            sqlx::query_as("SELECT kind, settings FROM item_type_of($1, $2)")
                .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                .bind(name)
                .fetch_one(pool)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"))
        };
        let mut told = Vec::new();
        for name in ["review", "book", "comment"] {
            let (before, after) = (read(&first, name).await, read(&second, name).await);
            let file = format!("item_type.{name}.yml");
            let text = |dir: &tempfile::TempDir| std::fs::read_to_string(dir.path().join(&file));
            told.push((name, before == after, text(&out).ok() == text(&again).ok()));
        }

        // A file that names a type nobody has is refused.
        let wrong = tempfile::tempdir().unwrap();
        let book = std::fs::read_to_string(out.path().join("item_type.book.yml")).unwrap();
        std::fs::write(
            wrong.path().join("item_type.book.yml"),
            book.replace("comment_type: review", "comment_type: nobody"),
        )
        .unwrap();
        let refused = import_config(&storage, &second, wrong.path(), false).await;
        let kept = read(&second, "book").await.1["comment_type"].clone();
        from.drop_at_exit();
        to.drop_at_exit();
        assert_eq!(told, ["review", "book", "comment"].map(|n| (n, true, true)));
        let said = format!("{:#}", refused.expect_err("no such comment type"));
        assert!(said.contains("nobody"), "{said}");
        assert_eq!(kept, json!("review"));
    });
}

/// Lists the statements sqlx runs.
#[derive(Clone, Default)]
struct Statements(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// The text of a statement: whole where the event has it, else its summary.
#[derive(Default)]
struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.record_str(field, &format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let text = matches!(field.name(), "summary" | "db.statement");
        if text && value.len() > self.0.len() {
            self.0 = value.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            let mut text = StatementText::default();
            event.record(&mut text);
            self.0.lock().unwrap().push(text.0);
        }
    }
}

/// The page at `path` of `site` and the statements a GET of it runs with every
/// cache of the server empty.
///
/// Empty, because a cache one of the two compared reads finds full and the other
/// does not is one statement more for the other: an account made by any other
/// test clears every server's users, and a permission is read again after a
/// minute. The app hears no other test's clears ([`common::own_site`]), and those
/// of the caches the whole process shares find nothing to clear.
async fn read_cold(
    site: &common::own_site::OwnSite,
    cookies: &str,
    path: &str,
) -> (String, Vec<String>) {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;
    let app = common::own_site::host_app();
    common::scoped_subscribers_see_every_callsite();
    app.state.clear_local_caches().await;
    let statements = Statements::default();
    let subscriber = tracing_subscriber::registry().with(statements.clone());
    let answer = app
        .request_with_cookies(site.get(path), cookies)
        .with_subscriber(subscriber)
        .await;
    assert_eq!(answer.status(), StatusCode::OK, "GET {path}");
    let bytes = to_bytes(answer.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let run = statements.0.lock().unwrap().clone();
    (String::from_utf8_lossy(&bytes).into_owned(), run)
}

/// The cookies of a new account of `site` that holds what a commenter does.
async fn commenter_of(site: &common::own_site::OwnSite) -> String {
    let app = common::own_site::host_app();
    let (name, password) = (common::owned_name("bg11p10-many"), "test-password-123");
    app.create_test_user(&name, password, &format!("{name}@example.com"))
        .await;
    sqlx::query("UPDATE users SET tenant_id = $2 WHERE name = $1")
        .bind(&name)
        .bind(site.tenant)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) SELECT r.id, p FROM roles r, \
         unnest($2::text[]) AS p WHERE r.tenant_id = $1 AND r.machine_name = 'authenticated' \
         ON CONFLICT DO NOTHING",
    )
    .bind(site.tenant)
    .bind(COMMENTER)
    .execute(&app.db)
    .await
    .unwrap();
    app.state.clear_local_caches().await;
    let login = Request::post("/user/login/json")
        .header(header::HOST, &site.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", common::test_ip_for(&name))
        .body(Body::from(
            json!({ "username": name, "password": password }).to_string(),
        ))
        .unwrap();
    let response = app.request(login).await;
    assert_eq!(response.status(), StatusCode::OK, "sign in on the site");
    common::extract_cookies(&response)
}

/// A page of 50 comments with fields, one of them a link to another item, runs
/// no more statements than one of 2, on the page and in the API.
#[test]
fn a_page_of_fifty_comments_reads_as_often_as_one_of_two() {
    run_test(async {
        let app = common::own_site::host_app();
        let site = common::own_site::own_site("p10many").await;
        let target_type = host_type(app, None).await;
        let link = json!({ "field_name": "about", "field_type": { "RecordReference": target_type },
                           "label": "About", "required": false, "cardinality": 1, "settings": {} });
        let comments = comment_type(app, &[rating(true), text("mood", "Mood"), link]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let cookies = commenter_of(&site).await;
        let mut hosts = Vec::new();
        for many in [2, 50] {
            let host = site.within(host_of(app, &host_name, "bg11p10 many")).await;
            let abouts = async |first: i32| {
                let mut made = Vec::new();
                for n in (first..many).step_by(4) {
                    let title = format!("bg11p10 about {n}");
                    made.push((n, site.within(host_of(app, &target_type, &title)).await));
                }
                made
            };
            let (a, b, c, d) = tokio::join!(abouts(0), abouts(1), abouts(2), abouts(3));
            // One by one: every comment writes its host.
            for (n, about) in [a, b, c, d].concat() {
                let id = common::comments::Seed::new(host, Uuid::nil(), "counted")
                    .store(&app.db)
                    .await;
                sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                    .bind(id)
                    .bind(&comments)
                    .bind(json!({ "rating": n % 5 + 1, "mood": format!("m{n}"), "about": about }))
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
            hosts.push(host);
        }
        for uri in ["/item/{id}", "/api/v1/item/{id}/comments"] {
            for cookies in [cookies.as_str(), ""] {
                let of = |host: Uuid| uri.replace("{id}", &host.to_string());
                let (_, few) = read_cold(&site, cookies, &of(hosts[0])).await;
                let (html, many) = read_cold(&site, cookies, &of(hosts[1])).await;
                assert!(html.contains("m49") && html.contains("ating"), "{html}");
                assert_eq!(
                    html.contains("id=\"comment_form\""),
                    uri == "/item/{id}" && !cookies.is_empty(),
                    "who is signed in is offered the form: {html}"
                );
                assert!(!few.is_empty(), "the list sees them");
                assert!(
                    many.len() <= few.len(),
                    "{uri}: {} statements for 50, {} for 2: {many:#?} and {few:#?}",
                    many.len(),
                    few.len()
                );
            }
        }
    });
}

// =============================================================================
// What was typed, several values of it
// =============================================================================

/// Three values each of a line of text, a number and a choice of five.
fn several() -> Vec<Value> {
    let choices: Vec<Value> = ["ash", "beech", "cedar", "elm"]
        .iter()
        .map(|key| json!({ "key": key, "label": key.to_uppercase() }))
        .collect();
    vec![
        json!({ "field_name": "lines", "field_type": { "Text": { "max_length": null } },
                "label": "Lines", "required": false, "cardinality": -1, "settings": {} }),
        json!({ "field_name": "marks", "field_type": "Integer", "label": "Marks",
                "required": false, "cardinality": 3,
                "settings": { "constraints": { "min": 1, "max": 5 } } }),
        json!({ "field_name": "trees", "field_type": "List", "label": "Trees",
                "required": false, "cardinality": -1,
                "settings": { "allowed_values": choices } }),
    ]
}

/// The values the controls of `form` hold for `name`: its slots in their order,
/// or the boxes ticked.
fn typed(form: &str, name: &str) -> Vec<String> {
    let tags = regex::Regex::new(r"(?s)<input\b[^>]*>").unwrap();
    let value = |tag: &str| {
        let found = regex::Regex::new(r#"value="([^"]*)""#).unwrap();
        found
            .captures(tag)
            .map_or(String::new(), |c| c[1].to_string())
    };
    let mut slots: Vec<(usize, String)> = Vec::new();
    let mut boxes = Vec::new();
    let ticked = regex::Regex::new(r"\schecked[\s>]").unwrap();
    for tag in tags.find_iter(form).map(|m| m.as_str()) {
        let rest = tag.split_once(&format!(r#"name="{name}["#)).map(|(_, r)| r);
        let Some(rest) = rest else { continue };
        let checked = ticked.is_match(tag);
        match rest.split(']').next().unwrap() {
            "" if checked => boxes.push(value(tag)),
            "" => {}
            delta => slots.push((delta.parse().unwrap(), value(tag))),
        }
    }
    slots.sort();
    assert!(
        slots
            .iter()
            .enumerate()
            .all(|(at, (delta, _))| at == *delta),
        "each slot once: {slots:?}"
    );
    slots.into_iter().map(|(_, v)| v).chain(boxes).collect()
}

/// What a visitor put in fields that hold several, `marks` holding a wrong one
/// when `wrong`.
fn put(wrong: bool) -> Vec<(&'static str, &'static str)> {
    vec![
        ("lines[0]", "one"),
        ("lines[1]", "two"),
        ("lines[2]", "three"),
        ("marks[0]", "4"),
        ("marks[1]", if wrong { "9" } else { "5" }),
        ("trees[]", "beech"),
        ("trees[]", "elm"),
    ]
}

/// `form` shows [`put`] again, with one more slot where another value fits, and
/// its "Add another" goes on from there.
async fn shows_put(app: &TestApp, cookies: &str, form: &str, wrong: bool, what: &str) {
    assert_eq!(
        typed(form, "lines"),
        ["one", "two", "three", ""],
        "{what}: {form}"
    );
    let second = if wrong { "9" } else { "5" };
    assert_eq!(typed(form, "marks"), ["4", second, ""], "{what}: {form}");
    assert_eq!(typed(form, "trees"), ["beech", "elm"], "{what}: {form}");
    let build = common::input_value_in(form, "_form_build_id").expect("a build id");
    let token = common::input_value_in(form, "_ajax_token").expect("a token for Add another");
    let request = Request::post("/system/ajax")
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-CSRF-Token", token)
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::from(
            json!({ "form_build_id": build, "trigger": "add_lines", "values": {} }).to_string(),
        ))
        .unwrap();
    let answer = send(app, cookies, request).await;
    assert_eq!(answer.status, StatusCode::OK, "{what}: {}", answer.html);
    assert!(answer.html.contains("lines[4]"), "{what}: {}", answer.html);
}

/// A preview and a refusal show a field that holds several values with every one
/// that was typed: each slot of a repeating field and each ticked box, on a
/// comment's forms.
#[test]
fn a_comment_shown_again_keeps_several_values() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &several()).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 several").await;
        let (_, cookies) = account(app, "bg11p10-sev", COMMENTER).await;
        for (wrong, button) in [(false, Some(("preview", "1"))), (true, None)] {
            let mut pairs = put(wrong);
            pairs.push(("body", "Typed"));
            pairs.extend(button);
            let answer = say(app, &cookies, host, &pairs).await;
            assert!(!answer.status.is_redirection(), "wrong {wrong}: saved");
            let form = common::form_in(&answer.html, "comment_form").expect("the form again");
            let what = format!("a new comment, wrong {wrong}");
            shows_put(app, &cookies, form, wrong, &what).await;
            if wrong {
                assert!(refused_beside(form, "marks"), "{form}");
            }
        }
        assert!(stored(app, host).await.is_empty());

        // The same of an edit, whose comment holds fewer values.
        let answer = say(
            app,
            &cookies,
            host,
            &[("body", "First"), ("lines[0]", "old"), ("trees[]", "ash")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let made = stored(app, host).await[0].0;
        let edit = format!("/comment/{made}/edit");
        let mut pairs = put(true);
        pairs.push(("body", "Typed"));
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let form = common::form_in(&answer.html, "comment_edit").expect("the form again");
        shows_put(app, &cookies, form, true, "an edit").await;
        // A value and a box taken away stay away.
        let pairs = [
            ("body", ""),
            ("subject", ""),
            ("lines[0]", ""),
            ("marks[0]", "9"),
        ];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let form = common::form_in(&answer.html, "comment_edit").expect("the form again");
        assert_eq!(typed(form, "lines"), [""], "{form}");
        assert!(typed(form, "trees").is_empty(), "{form}");
    });
}

/// The same of an item's own forms, which draw their fields through the same
/// function.
#[test]
fn an_item_shown_again_keeps_several_values() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("bg11p10_i{}", suffix());
        forget_type(app, &name);
        app.state
            .content_types()
            .replace(&name, &name, None, json!({ "fields": several() }))
            .await
            .expect("register the type");
        let boss = administrator(app).await;
        let ids = regex::Regex::new(r#"<form id="([^"]+)""#).unwrap();
        for add in [
            format!("/item/add/{name}"),
            format!("/admin/content/add/{name}"),
        ] {
            for (wrong, button) in [(false, Some(("preview", "1"))), (true, None)] {
                let html = page(app, &boss, &add).await;
                let form_id = |html: &str| {
                    let mut ids = ids.captures_iter(html).map(|c| c[1].to_string());
                    ids.find(|id| {
                        common::form_in(html, id)
                            .unwrap()
                            .contains(r#"name="title""#)
                    })
                    .expect("the item's form")
                };
                let mut pairs = put(wrong);
                pairs.push(("title", "Typed"));
                pairs.extend(button);
                let answer = submit(app, &boss, &add, &form_id(&html), &add, &pairs).await;
                assert!(
                    !answer.status.is_redirection(),
                    "{add}, wrong {wrong}: saved"
                );
                let form = common::form_in(&answer.html, &form_id(&answer.html)).unwrap();
                let what = format!("{add}, wrong {wrong}");
                shows_put(app, &boss, form, wrong, &what).await;
            }
        }
    });
}

/// A group of boxes and the slots of a repeating field are each named by the
/// field's label, and described by what is said of it and what is wrong with it.
#[test]
fn a_group_of_controls_says_what_it_is_of() {
    run_test(async {
        let app = shared_app().await;
        let mut fields = several();
        // One tree more than it may hold.
        fields[2]["cardinality"] = json!(2);
        let comments = comment_type(app, &fields).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 groups").await;
        let (_, cookies) = account(app, "bg11p10-grp", COMMENTER).await;
        let wrong_mark = [("body", "Typed"), ("marks[0]", "9")];
        let wrong_trees = [
            ("body", "Typed"),
            ("trees[]", "ash"),
            ("trees[]", "elm"),
            ("trees[]", "cedar"),
        ];
        let mut forms = Vec::new();
        for (name, pairs) in [("trees", &wrong_trees[..]), ("marks", &wrong_mark[..])] {
            let answer = say(app, &cookies, host, pairs).await;
            let form = common::form_in(&answer.html, "comment_form").expect("the form again");
            forms.push((name, form.to_string()));
        }
        let divs = regex::Regex::new(r"(?s)<div\b[^>]*>").unwrap();
        for (name, form) in &forms {
            let labelled = format!(r#"aria-labelledby="label-{name}""#);
            let group = divs
                .find_iter(form)
                .map(|m| m.as_str())
                .find(|tag| tag.contains(r#"role="group""#) && tag.contains(&labelled))
                .unwrap_or_else(|| panic!("{name}: {form}"));
            assert!(
                group.contains(&format!(r#"aria-describedby="error-{name}""#)),
                "{name}: {form}"
            );
            for id in ["label", "error"] {
                let id = format!(r#"id="{id}-{name}""#);
                assert_eq!(form.matches(&id).count(), 1, "{id}: {form}");
            }
        }
        let form = &forms[1].1;
        let slot = regex::Regex::new(r#"(?s)<input[^>]*name="marks\[0\]"[^>]*>"#).unwrap();
        let slot = slot.find(form).expect("the slot").as_str();
        for said in [
            r#"aria-labelledby="label-marks""#,
            r#"aria-describedby="error-marks""#,
            r#"aria-invalid="true""#,
        ] {
            assert!(slot.contains(said), "{said}: {slot}");
        }
    });
}

/// A comment's own text, and what the kernel keeps beside it, are shown and
/// written by rules of their own that no limit reaches, so none can be set on
/// them: the Field access screen and the tool offer the added fields alone, and
/// a config file that carries such a limit is refused.
#[test]
fn a_comments_own_fields_take_no_limit() {
    run_test(async {
        use trovato_kernel::config_storage::DirectConfigStorage;
        use trovato_kernel::config_storage::yaml::{export_config, import_config};
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let comments = comment_type(app, &[text(&mood, "Mood")]).await;
        let (boss, cookies) = common::owned_login(app, "bg11p10-lim", true).await;
        let screen = format!("/admin/structure/types/{comments}/access");
        let html = page(app, &cookies, &screen).await;
        assert!(html.contains(&format!("any__{mood}__view")), "{html}");
        for own in ["body", "parent", "tombstone"] {
            assert!(!html.contains(&format!("any__{own}__")), "{own}: {html}");
        }
        // Posted all the same, it changes nothing.
        let any = format!("any__{mood}__view");
        let any_edit = format!("any__{mood}__edit");
        let pairs = [(any.as_str(), "1"), (any_edit.as_str(), "1")];
        let answer = submit(app, &cookies, &screen, "field_access_form", &screen, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let limits = async || -> Vec<(String, bool)> {
            let settings: Value = sqlx::query_scalar("SELECT settings FROM item_type_of($1, $2)")
                .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                .bind(&comments)
                .fetch_one(&app.db)
                .await
                .unwrap();
            let fields = settings["fields"].as_array().unwrap().clone();
            let limited = |f: &Value| f["settings"].get("access").is_some();
            let name = |f: &Value| f["field_name"].as_str().unwrap().to_string();
            fields.iter().map(|f| (name(f), limited(f))).collect()
        };
        assert!(limits().await.iter().all(|(_, limited)| !limited));

        let boss: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&boss)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let raw = common::tool_token(app, boss).await;
        let mut told = Vec::new();
        for field in ["body", "parent", "tombstone", mood.as_str()] {
            let rule = |operation: &str| json!({ "field": field, "operation": operation, "anyone": false });
            let input = json!({ "content_type": comments, "rules": [rule("view"), rule("edit")] });
            let (status, body) = common::call_tool(app, &raw, "field_access_set", input).await;
            told.push((
                field,
                status == StatusCode::OK,
                body.to_string().contains(field),
            ));
        }
        let refused = |field| (field, false, true);
        assert_eq!(
            told,
            [
                refused("body"),
                refused("parent"),
                refused("tombstone"),
                (&mood, true, true)
            ]
        );
        let own = |name: &str| (name.to_string(), false);
        assert_eq!(
            limits().await,
            [
                own("body"),
                own("parent"),
                own("tombstone"),
                (mood.clone(), true)
            ]
        );

        // The type's own file goes in again, and one with a limit on the text does not.
        let (out, one) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let storage = DirectConfigStorage::new(app.db.clone());
        export_config(&storage, &app.db, out.path(), false)
            .await
            .expect("export");
        let file = format!("item_type.{comments}.yml");
        let good = std::fs::read_to_string(out.path().join(&file)).unwrap();
        std::fs::write(one.path().join(&file), &good).unwrap();
        import_config(&storage, &app.db, one.path(), false)
            .await
            .expect("the type as it is");
        let mut wrong: serde_yml::Value = serde_yml::from_str(&good).unwrap();
        wrong["settings"]["fields"][0]["settings"] =
            serde_yml::from_str("{ access: { view: true } }").unwrap();
        std::fs::write(
            one.path().join(&file),
            serde_yml::to_string(&wrong).unwrap(),
        )
        .unwrap();
        let refused = import_config(&storage, &app.db, one.path(), false)
            .await
            .expect_err("a limit on the text");
        let said = format!("{refused:#}");
        assert!(said.contains("body") && said.contains("access"), "{said}");
        assert!(!limits().await[0].1);
        // What limits nothing is no limit.
        for open in ["{ access: {} }", "{ access: { view: false } }"] {
            wrong["settings"]["fields"][0]["settings"] = serde_yml::from_str(open).unwrap();
            std::fs::write(
                one.path().join(&file),
                serde_yml::to_string(&wrong).unwrap(),
            )
            .unwrap();
            import_config(&storage, &app.db, one.path(), false)
                .await
                .unwrap_or_else(|e| panic!("{open}: {e:#}"));
        }
    });
}

/// What a writer may not edit is refused by its name alone: the answer is the
/// same whether the comment holds a value there or none, and whether what is
/// sent is that value, another or nothing.
#[test]
fn a_refused_write_tells_nothing_of_what_is_held() {
    run_test(async {
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let s = secret_in(app, &mood).await;
        for body in ["Holds one", "Holds none"] {
            let answer = say(app, &s.outsider.1, s.host, &[("body", body)]).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        }
        let mine = stored(app, s.host).await;
        let (holds, empty) = (mine[2].0, mine[3].0);
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(holds)
            .bind(json!({ &mood: s.word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(holds);
        let mine = stored(app, s.host).await;

        let formatted = json!({ "value": "x", "format": "full_html" });
        let sent = [
            json!(s.word),
            json!("another"),
            Value::Null,
            json!([]),
            formatted,
        ];
        let raw = common::tool_token(app, s.outsider.0).await;
        let mut answers: std::collections::BTreeMap<&str, std::collections::BTreeSet<String>> =
            Default::default();
        // Every answer names its own request.
        let same = |told: &str, id: Uuid| {
            let request = regex::Regex::new(r#""request_id":\s*"[^"]*""#).unwrap();
            let told = told.replace(&id.to_string(), "");
            request.replace_all(&told, "").into_owned()
        };
        for value in &sent {
            let fields = json!({ &mood: value });
            for id in [holds, empty] {
                let uri = format!("/api/v1/comment/{id}");
                let change = json!({ "body": "Changed", "fields": fields });
                let answer = send_json(app, &s.outsider.1, "PUT", &uri, &change).await;
                assert_eq!(
                    answer.status,
                    StatusCode::FORBIDDEN,
                    "{value}: {}",
                    answer.html
                );
                let told = same(&answer.html, id);
                answers.entry("change").or_default().insert(told);

                let input = json!({ "id": id, "fields": fields });
                let (status, body) = common::call_tool(app, &raw, "item_update", input).await;
                let told = same(&format!("{status} {body}"), id);
                answers.entry("tool").or_default().insert(told);
            }
            let uri = format!("/api/v1/item/{}/comments", s.host);
            let new = json!({ "body": "New", "fields": fields });
            let answer = send_json(app, &s.outsider.1, "POST", &uri, &new).await;
            assert_eq!(
                answer.status,
                StatusCode::FORBIDDEN,
                "{value}: {}",
                answer.html
            );
            let told = same(&answer.html, s.host);
            answers.entry("new").or_default().insert(told);
        }
        for (door, told) in &answers {
            assert_eq!(told.len(), 1, "{door} answers one thing: {told:?}");
        }
        let after = stored(app, s.host).await;
        assert_eq!(after, mine, "nothing was written");

        // The forms ask for none of it and read none of it.
        let mut told = std::collections::BTreeSet::new();
        for value in [s.word.as_str(), "another", ""] {
            for id in [holds, empty] {
                let edit = format!("/comment/{id}/edit");
                let pairs = [("body", "Changed"), (mood.as_str(), value)];
                let answer = submit(app, &s.outsider.1, &edit, "comment_edit", &edit, &pairs).await;
                let html = answer.html.replace(&id.to_string(), "");
                told.insert(format!("{} {html}", answer.status));
            }
        }
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(stored(app, s.host).await[2].2[&mood], json!(s.word));
    });
}

/// A comment has no page, whatever a file or a form says of its type, so the
/// words of its added fields are in no search.
#[test]
fn a_comment_type_never_has_pages() {
    run_test(async {
        use trovato_kernel::config_storage::DirectConfigStorage;
        use trovato_kernel::config_storage::yaml::{export_config, import_config};
        let app = shared_app().await;
        let place = format!("place_{}", suffix());
        let comments = comment_type(app, &[text(&place, "Place")]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 pages").await;
        let (_, cookies) = account(app, "bg11p10-pag", COMMENTER).await;
        let word = format!("quokka{}", suffix());
        let has_page = async || -> Value {
            let held: Option<Value> =
                sqlx::query_scalar("SELECT settings -> 'has_page' FROM item_type_of($1, $2)")
                    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                    .bind(&comments)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            held.unwrap_or_default()
        };
        let types = app.state.content_types();
        let mut told = Vec::new();

        let (out, one) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let storage = DirectConfigStorage::new(app.db.clone());
        export_config(&storage, &app.db, out.path(), false)
            .await
            .expect("export");
        let file = format!("item_type.{comments}.yml");
        let good = std::fs::read_to_string(out.path().join(&file)).unwrap();
        assert!(good.contains("has_page: false"), "{good}");
        for (what, line) in [("without it", ""), ("with it on", "has_page: true")] {
            let changed = good.replace("has_page: false", line);
            std::fs::write(one.path().join(&file), changed).unwrap();
            import_config(&storage, &app.db, one.path(), false)
                .await
                .unwrap_or_else(|e| panic!("{what}: {e:#}"));
            types.reload_from_db().await.unwrap();
            told.push((format!("a file {what}"), has_page().await));
        }
        types
            .update(&comments, &comments, None, json!({ "has_page": true }))
            .await
            .expect("an update");
        told.push(("an update".to_string(), has_page().await));
        let mut settings = comment_settings(&[text(&place, "Place")]);
        settings["has_page"] = json!(true);
        types
            .replace(&comments, &comments, None, settings)
            .await
            .expect("a new definition");
        told.push(("a new definition".to_string(), has_page().await));
        assert!(
            told.iter().all(|(_, on)| *on == json!(false)),
            "a comment type has no pages: {told:?}"
        );

        let answer = say(app, &cookies, host, &[("body", "Said"), (&place, &word)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let made = stored(app, host).await[0].0;
        let found: bool = sqlx::query_scalar(
            "SELECT COALESCE(search_vector @@ plainto_tsquery('simple', $2), false) \
             FROM item WHERE id = $1",
        )
        .bind(made)
        .bind(&word)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(!found, "a comment's field is in the search");
    });
}

/// What an erased account's comment leaves behind has none of its values in any
/// version, and holds back none that nobody else may have: another comment can
/// then be given it.
#[test]
fn an_erased_comment_leaves_no_value_and_no_claim() {
    run_test(async {
        let app = shared_app().await;
        let mut ticket = text("ticket", "Ticket");
        ticket["settings"] = json!({ "constraints": { "unique": true } });
        let comments = comment_type(app, &[ticket]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 erased").await;
        let (writer, cookies) = account(app, "bg11p10-gone", COMMENTER).await;
        let (_, other) = account(app, "bg11p10-stay", COMMENTER).await;
        let (first, second) = (format!("t{}", suffix()), format!("u{}", suffix()));
        let answer = say(app, &cookies, host, &[("body", "One"), ("ticket", &first)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let id = stored(app, host).await[0].0;
        let edit = format!("/comment/{id}/edit");
        let pairs = [("body", "Two"), ("ticket", second.as_str())];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let answer = answer_to(app, &other, host, id, &[("body", "A reply")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);

        let claims = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM item_unique WHERE item_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let versions = async || -> Vec<String> {
            sqlx::query_scalar("SELECT fields::text FROM item_revision WHERE item_id = $1")
                .bind(id)
                .fetch_all(&app.db)
                .await
                .unwrap()
        };
        let holds = |all: &[String]| {
            all.iter()
                .filter(|v| v.contains(&first) || v.contains(&second))
                .count()
        };
        assert_eq!((claims().await, holds(&versions().await)), (1, 2));
        let taken = say(app, &other, host, &[("body", "Mine"), ("ticket", &second)]).await;
        // Refused as the save finds it, on the form still holding what was typed.
        assert!(!taken.status.is_redirection(), "another holds it");
        let form = common::form_in(&taken.html, "comment_form").expect("the form again");
        assert!(
            refused_beside(form, "ticket") && form.contains(&second) && form.contains("Mine"),
            "{form}"
        );
        assert_eq!(stored(app, host).await.len(), 2, "nothing was written");

        assert!(
            Box::pin(trovato_kernel::models::User::delete(&app.db, writer))
                .await
                .expect("erase the account")
        );
        assert_eq!((claims().await, holds(&versions().await)), (0, 0));
        let answer = say(app, &other, host, &[("body", "Mine"), ("ticket", &second)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
    });
}

/// Deleting a limited field asks with a word on what goes with it: the limit
/// does, the values stay. An open field has nothing to say.
#[test]
fn deleting_a_limited_field_says_its_limit_goes() {
    run_test(async {
        let app = shared_app().await;
        let mut shut = text("shut", "Shut");
        shut["settings"] = json!({ "access": { "view": true } });
        let comments = comment_type(app, &[shut, text("open", "Open")]).await;
        let boss = administrator(app).await;
        for (field, said) in [("shut", true), ("open", false)] {
            let ask = format!("/admin/structure/types/{comments}/fields/{field}/delete");
            let html = page(app, &boss, &ask).await;
            assert_eq!(html.contains("limit goes with it"), said, "{field}: {html}");
            assert_eq!(
                html.contains("nobody is shown them"),
                said,
                "{field}: {html}"
            );
            assert!(!html.contains("everybody who may see the item"), "{html}");
        }
        // Content goes on showing what is stored in it, and the page says so.
        let page_type = host_type(app, None).await;
        let mut shut = text("shut", "Shut");
        shut["settings"] = json!({ "access": { "view": true } });
        app.state
            .content_types()
            .replace(&page_type, &page_type, None, json!({ "fields": [shut] }))
            .await
            .expect("a limited field of content");
        let ask = format!("/admin/structure/types/{page_type}/fields/shut/delete");
        let html = page(app, &boss, &ask).await;
        assert!(html.contains("limit goes with it"), "{html}");
        assert!(html.contains("everybody who may see the item"), "{html}");
        assert!(!html.contains("nobody is shown them"), "{html}");
    });
}

/// Deleting a limited field takes its limit away and keeps its values, so nobody
/// is told what the comments hold there, by any route that answers with a whole
/// comment, a column of one, or a choice or an order made by one: a field the
/// type does not have is a field no comment has. The administrator too, whose
/// save of the whole comment keeps the value all the same. A new field of the
/// name shows it.
#[test]
fn a_deleted_fields_values_are_told_to_nobody() {
    run_test(async {
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let s = secret_in(app, &mood).await;
        app.state
            .content_types()
            .delete_field(&s.comments, &mood)
            .await
            .expect("delete the field");
        app.state
            .content_types()
            .add_field(&s.comments, "place", "Place", "text")
            .await
            .expect("another field");
        let path = format!("fields.{mood}");
        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let base = |more: Value| {
            let mut made = json!({ "base_table": "item", "kinds": ["comment"],
                                   "filters": [on_host] });
            for (key, value) in more.as_object().unwrap() {
                made[key] = value.clone();
            }
            made
        };
        let filter = |operator: &str, value: Value| json!({ "filters": [on_host, { "field": path, "operator": operator, "value": value }] });
        let joined = |fields: Value| {
            json!({ "base_table": "item", "item_type": s.host_name, "fields": fields,
                    "relationships": [{ "name": "said", "target_table": "item",
                        "join_type": "inner", "local_field": "id", "foreign_field": "host_id" }] })
        };
        let column = json!([{ "field_name": "id" },
            { "field_name": path, "table_alias": "said", "label": "mood" }]);
        let whole = json!([{ "field_name": "id" },
            { "field_name": "fields", "table_alias": "said", "label": "everything" }]);
        let typed = json!({ "item_type": s.comments });
        // Each gather, and how many comments of the two it lists.
        let gathers = [
            ("whole rows", base(json!({})), 2),
            ("whole rows of the type", base(typed), 2),
            (
                "the column",
                base(json!({ "fields": [{ "field_name": "id" },
                                        { "field_name": path, "label": "mood" }] })),
                2,
            ),
            (
                "the fields",
                base(json!({ "fields": [{ "field_name": "id" }, { "field_name": "fields" }] })),
                2,
            ),
            (
                "chosen by the value",
                base(filter("equals", json!(s.word))),
                0,
            ),
            (
                "chosen by another",
                base(filter("not_equals", json!(s.word))),
                0,
            ),
            ("chosen by any", base(filter("is_not_null", Value::Null)), 0),
            ("chosen by none", base(filter("is_null", Value::Null)), 2),
            ("a joined column", joined(column), 2),
            ("a joined comment", joined(whole), 2),
        ];
        let boss = administrator(app).await;
        let everyone = [boss.as_str(), &s.reader.1, &s.outsider.1, ""];
        let mut told = Vec::new();
        for (what, definition, rows) in gathers {
            let id = gather(app, definition).await;
            for (who, cookies) in ["boss", "reader", "outsider", "visitor"]
                .iter()
                .zip(everyone)
            {
                let html = page(app, cookies, &format!("/api/v1/query/{id}/execute")).await;
                let listed: Value = serde_json::from_str(&html).unwrap();
                if html.contains(&s.word) || listed["total"] != json!(rows) {
                    told.push(format!("{what}, {who}: {}", listed["total"]));
                }
            }
        }
        // The order: the two comments change values, and the rows stay put.
        let id = gather(
            app,
            base(json!({ "sorts": [{ "field": path, "direction": "asc" }],
                         "fields": [{ "field_name": "id" }] })),
        )
        .await;
        let order = async || {
            let html = page(app, &boss, &format!("/api/v1/query/{id}/execute")).await;
            serde_json::from_str::<Value>(&html).unwrap()["data"].clone()
        };
        let before = order().await;
        assert_eq!(before.as_array().map(Vec::len), Some(2), "{before}");
        let hold = async |id: Uuid, value: &str| {
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(id)
                .bind(json!({ mood.as_str(): value }))
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(id);
        };
        hold(s.comment, "zzzz").await;
        hold(s.other, "aaaa").await;
        if order().await != before {
            told.push("the order".to_string());
        }
        hold(s.comment, &s.word).await;

        // One comment, by every door.
        for (who, cookies) in ["boss", "reader", "outsider", "visitor"]
            .iter()
            .zip(everyone)
        {
            for uri in [
                format!("/api/v1/item/{}", s.comment),
                format!("/api/v1/comment/{}", s.comment),
                format!("/api/v1/item/{}/comments", s.host),
                format!("/item/{}", s.host),
            ] {
                let mut answer = get(app, cookies, &uri).await;
                if answer.status.is_redirection() {
                    let to = answer.location.clone();
                    answer = get(app, cookies, &to).await;
                }
                assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.html);
                if answer.html.contains(&s.word) {
                    told.push(format!("{uri}, {who}"));
                }
            }
        }
        let mut comment = app
            .state
            .items()
            .load(s.comment)
            .await
            .unwrap()
            .expect("the comment");
        app.state
            .items()
            .filter_item_fields(&mut comment, &admin(), "view")
            .await;
        if comment.fields.get(&mood).is_some() {
            told.push("a comment read for a tool or a plugin".to_string());
        }
        assert!(told.is_empty(), "told: {told:#?}");

        // Whoever saves the whole comment as they read it keeps what is there.
        comment.fields["place"] = json!("Oslo");
        app.state
            .items()
            .update(
                s.comment,
                serde_json::from_value(json!({ "fields": comment.fields })).unwrap(),
                &admin(),
            )
            .await
            .expect("save the comment")
            .expect("the comment");
        let kept = stored(app, s.host).await.remove(0).2;
        assert_eq!(kept["place"], json!("Oslo"), "{kept}");
        assert_eq!(kept[&mood], json!(s.word), "{kept}");

        app.state
            .content_types()
            .add_field(&s.comments, &mood, "Mood", "text")
            .await
            .expect("the field again");
        let html = page(app, "", &format!("/api/v1/comment/{}", s.comment)).await;
        assert!(html.contains(&s.word), "a new field of the name: {html}");
    });
}

/// A content item keeps showing what is stored under a name its type no longer
/// has, as it always has: only a comment's is withheld.
#[test]
fn a_content_items_value_without_a_field_is_shown_as_before() {
    run_test(async {
        let app = shared_app().await;
        let host_name = host_type(app, None).await;
        let host = host_of(app, &host_name, "bg11p10 leftover").await;
        let word = format!("left{}", suffix());
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(host)
            .bind(json!({ "gone": word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(host);
        let html = page(app, "", &format!("/api/v1/item/{host}")).await;
        assert!(html.contains(&word), "{html}");
        // A gather of content and comments chooses content by a field the
        // comments do not have, and lists the comments where it only orders.
        let (_, cookies) = account(app, "bg11p10-left", COMMENTER).await;
        let answer = say(app, &cookies, host, &[("body", "Here")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        // An administrator, whom such a gather lists both kinds to.
        let boss = administrator(app).await;
        let of = json!({ "field": "author_id", "operator": "is_not_null", "value": null });
        for (more, rows) in [
            (
                json!({ "sorts": [{ "field": "fields.gone", "direction": "asc" }] }),
                2,
            ),
            (
                json!({ "filters": [of, { "field": "fields.gone", "operator": "equals",
                                          "value": word }] }),
                1,
            ),
        ] {
            let mut made = json!({ "base_table": "item", "kinds": ["content", "comment"] });
            for (key, value) in more.as_object().unwrap() {
                made[key] = value.clone();
            }
            // Of this item and its comment alone.
            let ids: Vec<Uuid> = stored(app, host)
                .await
                .into_iter()
                .map(|c| c.0)
                .chain([host])
                .collect();
            let only = json!({ "field": "id", "operator": "in", "value": ids });
            match made["filters"].as_array_mut() {
                Some(filters) => filters.push(only),
                None => made["filters"] = json!([only]),
            }
            let id = gather(app, made).await;
            let html = page(app, &boss, &format!("/api/v1/query/{id}/execute")).await;
            let listed: Value = serde_json::from_str(&html).unwrap();
            assert_eq!(listed["total"], json!(rows), "{html}");
            assert!(html.contains(&word), "{html}");
        }
    });
}

/// What everybody is shown of a comment is told to a plugin value by value: a
/// link to an item a visitor may not open is left out, its text included, and
/// neither a link nor a reference says which item or tag it names.
#[test]
fn a_plugin_is_told_the_values_everybody_is_shown() {
    run_test(async {
        let app = recording_app();
        let host_name = host_type(app, None).await;
        let field = |name: &str, kind: Value, many: bool| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": if many { -1 } else { 1 }, "settings": {} })
        };
        let comments = comment_type(
            app,
            &[
                text("mood", "Mood"),
                text("empty", "Empty"),
                field("links", json!("Link"), true),
                field("link", json!("Link"), false),
                field("near", json!({ "RecordReference": host_name }), false),
            ],
        )
        .await;
        let talked = host_type(app, Some(&comments)).await;
        let host = host_of(app, &talked, "bg11p10 public").await;
        let open = host_of(app, &host_name, "bg11p10 open").await;
        let shut = host_of(app, &host_name, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let payload = json!({ "body": "said", "fields": {
            "mood": "glad",
            "links": [
                { "target_item": open, "title": "Open to all" },
                { "target_item": shut, "title": "Merger with Acme" },
                { "target_item": open },
                { "uri": "https://example.com/casino", "title": "Play" },
            ],
            "link": { "target_item": shut, "title": "Merger with Acme" },
            "near": open,
        } });
        let uri = format!("/api/v1/item/{host}/comments");
        let boss = administrator(app).await;
        let answer = send_json(app, &boss, "POST", &uri, &payload).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let id: Uuid = answer.json()["id"].as_str().unwrap().parse().unwrap();
        let key = format!("plugin.{PLUGIN}.c.{}", id.simple());
        let (pool, owned) = (app.db.clone(), key.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                .bind(owned)
                .execute(&pool)
                .await;
        });
        let calls = match trovato_kernel::models::SiteConfig::get(&app.db, &key)
            .await
            .unwrap()
        {
            Some(Value::String(raw)) => serde_json::from_str(&raw).unwrap(),
            Some(calls) => calls,
            None => panic!("nothing recorded"),
        };
        assert_eq!(
            calls[0]["payload"]["public_fields"],
            json!({
                "mood": "glad",
                "empty": null,
                // The third has no text of its own: a page prints the item's title.
                "links": [{ "title": "Open to all" }, { "title": "bg11p10 open" },
                          { "uri": "https://example.com/casino", "title": "Play" }],
                "link": null,
            }),
            "{calls}"
        );
    });
}

/// A gather's row of a comment has no link to an item its viewer may not open,
/// however the gather names the field, and none tells what the link says by the
/// rows it lists, their order or a filter's choices. Who may open the item finds
/// it in the comment's row. A link to an item everybody may open is in everybody's
/// row, and text that only looks like a link is text.
#[test]
fn a_gather_of_comments_gives_no_link_to_an_item_its_viewer_may_not_open() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let types = app.state.content_types();
        let open = trovato_kernel::content::field_limits::FieldLimits {
            view: false,
            edit: false,
        };
        types
            .set_field_limits(&s.comments, &[("mood".to_string(), open)])
            .await
            .expect("no limit");
        for name in ["see", "sees", "open"] {
            types
                .add_field(&s.comments, name, name, "link")
                .await
                .expect("a link");
        }
        let shut = host_of(app, &host_type(app, None).await, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let word = format!("merger{}", suffix());
        let link = json!({ "target_item": shut, "title": word });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(s.comment)
            .bind(json!({ "see": link, "sees": [away, link],
                          "open": { "target_item": s.host, "title": "Open to all" },
                          "mood": json!({ "target_item": Uuid::nil(), "title": "typed" })
                              .to_string() }))
            .execute(&app.db)
            .await
            .unwrap();
        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let relation = json!([{ "name": "said", "target_table": "item", "join_type": "inner",
                                "local_field": "id", "foreign_field": "host_id" }]);
        let boss = administrator(app).await;
        let mut told = Vec::new();
        for (field, kept) in [
            ("fields.see", None),
            ("fields.sees", Some("Away")),
            ("fields.see.title", None),
            ("fields", Some("Away")),
            ("fields", Some("typed")),
            ("fields", Some("Open to all")),
            ("fields.open", Some("Open to all")),
            ("fields.mood", Some("typed")),
        ] {
            let listed = json!({ "base_table": "item", "kinds": ["comment"], "filters": [on_host],
                "fields": [{ "field_name": "id" }, { "field_name": field, "label": "told" }] });
            let joined = json!({ "base_table": "item", "item_type": s.host_name,
                "relationships": relation, "fields": [{ "field_name": "id" },
                    { "field_name": field, "table_alias": "said", "label": "told" }] });
            for (what, definition) in [("listed", listed), ("joined", joined)] {
                let id = gather(app, definition).await;
                let run = format!("/api/v1/query/{id}/execute");
                let html = page(app, "", &run).await;
                let all: Value = serde_json::from_str(&html).unwrap();
                assert_eq!(all["total"], json!(2), "{what}, {field}: {html}");
                if html.contains(&word) || html.contains(&shut.to_string()) {
                    told.push(format!("{what}, {field}: {html}"));
                }
                let hides = matches!(field, "fields.see" | "fields.sees" | "fields");
                if what == "listed" && hides {
                    let html = page(app, &boss, &run).await;
                    assert!(html.contains(&word), "{field}: {html}");
                }
                if what == "listed"
                    && let Some(kept) = kept
                {
                    assert!(html.contains(kept), "{field}: {html}");
                }
            }
        }
        for (field, value, total) in [("see", word.as_str(), 0), ("mood", "typed", 1)] {
            let said = json!({ "field": format!("fields.{field}"), "operator": "contains",
                               "value": value });
            let chosen = json!({ "base_table": "item", "kinds": ["comment"],
                                 "filters": [on_host, said] });
            let id = gather(app, chosen).await;
            let html = page(app, "", &format!("/api/v1/query/{id}/execute")).await;
            if serde_json::from_str::<Value>(&html).unwrap()["total"] != json!(total) {
                told.push(format!("chosen by {field}: {html}"));
            }
        }
        // The order: what the link says moves no row.
        let id = gather(
            app,
            json!({ "base_table": "item", "kinds": ["comment"], "filters": [on_host],
                    "fields": [{ "field_name": "id" }],
                    "sorts": [{ "field": "fields.see", "direction": "asc" }] }),
        )
        .await;
        let mut orders = Vec::new();
        for title in ["aaaa", "zzzz"] {
            for (id, title) in [(s.comment, title), (s.other, "mmmm")] {
                sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                    .bind(id)
                    .bind(json!({ "see": { "target_item": shut, "title": title } }))
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
            let html = page(app, "", &format!("/api/v1/query/{id}/execute")).await;
            orders.push(serde_json::from_str::<Value>(&html).unwrap()["data"].clone());
        }
        if orders[0] != orders[1] {
            told.push(format!("the order: {orders:?}"));
        }
        // The values a filter offers: to an administrator, who alone is offered
        // a comment's.
        let id = gather(
            app,
            json!({ "base_table": "item", "kinds": ["comment"], "item_type": s.comments,
                    "filters": [on_host, { "field": "fields.see", "operator": "equals",
                        "value": null, "exposed": true,
                        "widget": { "type": "dynamic_options", "source_field": "fields.see" } }],
            }),
        )
        .await;
        let html = page(app, &boss, &format!("/gather/{id}")).await;
        // The rows below the form show it to who may open the item.
        let form = html.split("</form>").next().unwrap();
        if form.contains("zzzz") {
            told.push(format!("the choices: {form}"));
        }
        assert!(told.is_empty(), "told: {told:#?}");
    });
}

/// The rows of content are as they were: a link left under another field stays
/// as it is stored.
#[test]
fn a_gather_of_content_gives_a_link_left_under_another_field_as_before() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        app.state
            .content_types()
            .replace(
                &item_type,
                &item_type,
                None,
                json!({ "fields": [text("was", "Was")] }),
            )
            .await
            .unwrap();
        let item = host_of(app, &item_type, "bg11p10 was").await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({ "was": { "target_item": item, "title": "Merger with Acme" } }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(item);
        let filter = json!([{ "field": "fields.was", "operator": "contains", "value": "Acme" }]);
        for fields in [
            json!([]),
            json!([{ "field_name": "id" }, { "field_name": "fields" }]),
            json!([{ "field_name": "id" }, { "field_name": "fields.was" }]),
            json!([{ "field_name": "id" }, { "field_name": "fields.was.title" }]),
        ] {
            let id = gather(
                app,
                json!({ "base_table": "item", "item_type": item_type, "filters": filter,
                        "fields": fields }),
            )
            .await;
            let html = page(app, "", &format!("/api/v1/query/{id}/execute")).await;
            assert!(html.contains("Merger with Acme"), "{fields}: {html}");
        }
    });
}

/// Store a `full` lens of `comment_type` that draws `notes` with a separator and
/// keeps `empty` when nothing is in them.
async fn keep_empty(app: &TestApp, comment_type: &str, empty: &[&str]) {
    use trovato_kernel::display::{lens::LensConfig, store};
    let fields = app
        .state
        .content_types()
        .get(comment_type)
        .expect("the type")
        .fields;
    let mut drawn = vec![json!({ "field": "notes", "values": { "separator": " / " } })];
    drawn.extend(
        empty
            .iter()
            .map(|f| json!({ "field": f, "hide_empty": false })),
    );
    let config: LensConfig = serde_json::from_value(json!({ "fields": drawn })).unwrap();
    store::save(&app.db, comment_type, "full", &config, &fields)
        .await
        .expect("store the lens")
        .expect("a lens the fields allow");
    let (pool, name) = (app.db.clone(), comment_type.to_string());
    defer_cleanup(move || async move {
        let _ = store::delete(&pool, &name, "full").await;
    });
}

/// Several values of a field are drawn, each of them, wherever a comment is: in
/// the preview, in the thread and in the moderation list. A field left empty
/// is not drawn at all.
#[test]
fn every_value_of_a_field_is_drawn_and_an_empty_one_is_not() {
    run_test(async {
        let app = shared_app().await;
        let many = |name: &str, kind: Value| {
            json!({ "field_name": name, "field_type": kind, "label": name.to_uppercase(),
                    "required": false, "cardinality": -1, "settings": {} })
        };
        let comments = comment_type(
            app,
            &[
                many("marks", json!("Integer")),
                many("lines", json!({ "Text": { "max_length": null } })),
                many("days", json!("Date")),
                many("notes", json!("TextLong")),
                many("mails", json!("Email")),
                text("mood", "Mood"),
                json!({ "field_name": "story", "field_type": "TextLong", "label": "Story",
                        "required": false, "cardinality": 1, "settings": {} }),
            ],
        )
        .await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 drawn").await;
        let mark = suffix();
        let (_, cookies) = account(app, "bg11p10-drawn", COMMENTER).await;
        let body = format!("Marked {mark}");
        let (first, second) = (format!("one <b>{mark}"), format!("two {mark}"));
        let pairs = [
            ("body", body.as_str()),
            ("marks[0]", "4"),
            ("marks[1]", "2"),
            ("marks[2]", "3"),
            ("lines[0]", &first),
            ("lines[1]", &second),
            ("days[0]", "2026-12-30"),
            ("days[1]", "2026-12-31"),
            ("notes[0]", "Ash"),
            ("notes[1]", "Elm"),
            ("mails[0]", "a@example.com"),
            ("mails[1]", "b@example.com"),
            ("mood", ""),
            ("story", ""),
        ];
        let mut preview = pairs.to_vec();
        preview.push(("preview", "1"));
        let answer = say(app, &cookies, host, &preview).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let end = answer.html.find("<form").expect("the form after it");
        let previewed = answer.html[..end].to_string();
        let answer = say(app, &cookies, host, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        // One stored before an empty text was kept as none.
        let id = stored(app, host).await[0].0;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(id)
            .bind(json!({ "mood": "", "story": { "value": " ", "format": "filtered_html" } }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(id);
        let thread = page(app, "", &format!("/item/{host}")).await;
        let boss = administrator(app).await;
        // Its own row, asked for by its text: the comments of other tests can
        // fill the first page of the list.
        let list = page(app, &boss, &format!("/admin/content/comments?q={mark}")).await;
        let row = list
            .split("<tr")
            .find(|row| row.contains(&format!("id=\"row-{id}\"")))
            .unwrap_or_else(|| panic!("the comment must be in the list: {list}"));
        for (what, html) in [
            ("the preview", previewed.as_str()),
            ("the thread", article(&thread, id)),
            ("the moderation list", row),
        ] {
            for (label, values) in [
                ("MARKS", "4, 2, 3".to_string()),
                ("LINES", format!("one &lt;b&gt;{mark}, two {mark}")),
                ("DAYS", "2026-12-30, 2026-12-31".to_string()),
                ("MAILS", "a@example.com, b@example.com".to_string()),
            ] {
                assert!(shows(html, label, &values), "{what}, {label}: {html}");
            }
            // Long texts each in a block of its own.
            let apart = words(html).split_whitespace().any(|word| word == "Ash");
            assert!(apart && html.contains("Elm"), "{what}: {html}");
            assert_eq!(html.matches("field__item").count(), 2, "{what}: {html}");
            for empty in ["Mood", "field-mood", "field-story"] {
                assert!(!html.contains(empty), "{what}, {empty}: {html}");
            }
        }
        // A lens that sets a separator has it between the texts, and one that
        // keeps an empty field draws its label, as it does for content.
        keep_empty(app, &comments, &["mood", "story"]).await;
        let thread = page(app, "", &format!("/item/{host}")).await;
        let html = article(&thread, id);
        for label in ["Mood", "Story"] {
            assert!(html.contains(&format!("{label}:")), "{label}: {html}");
        }
        assert!(words(html).contains("Ash / Elm"), "{html}");
        // A content page draws what it always drew: nothing of a list.
        let page_type = host_type(app, None).await;
        app.state
            .content_types()
            .replace(
                &page_type,
                &page_type,
                None,
                json!({ "fields": [many("marks", json!("Integer"))] }),
            )
            .await
            .unwrap();
        let item = host_of(app, &page_type, "bg11p10 content").await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({ "marks": [4, 2, 3] }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(item);
        let html = page(app, "", &format!("/item/{item}")).await;
        assert!(!html.contains("MARKS"), "{html}");
    });
}

// =============================================================================
// A person's own data export
// =============================================================================

/// The writer of a comment is given, in the export of their own data, what the
/// pages show them of it: not a field limited to others that a moderator filled
/// in, nor a value whose field is gone. One whose role may see the field has it.
#[test]
fn a_persons_export_gives_what_they_may_see_of_their_comments() {
    run_test(async {
        let app = shared_app().await;
        let made = secret_in(app, "shut").await;
        app.state
            .content_types()
            .add_field(&made.comments, "open", "Open", "text")
            .await
            .expect("give the type an open field");
        for ((who, cookies), sees) in [(&made.outsider, false), (&made.reader, true)] {
            for held in [
                json!({ "shut": "between us", "open": "for all", "gone": "of old" }),
                json!({ "shut": "between us", "gone": "of old" }),
            ] {
                let id = common::comments::Seed::new(made.host, *who, "in my words")
                    .store(&app.db)
                    .await;
                sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                    .bind(id)
                    .bind(&made.comments)
                    .bind(&held)
                    .execute(&app.db)
                    .await
                    .unwrap();
                let _ = app
                    .state
                    .rate_limiter()
                    .reset("data_export", &who.to_string())
                    .await;
                let export = get(app, cookies, "/user/data-export.json").await;
                assert_eq!(export.status, StatusCode::OK, "{}", export.html);
                assert_eq!(export.html.contains("between us"), sees, "{}", export.html);
                assert!(!export.html.contains("of old"), "{}", export.html);
                let export = export.json();
                let mine = export["comments"].as_array().unwrap().iter();
                let mine = mine
                    .filter(|c| c["trovato:id"] == json!(id))
                    .collect::<Vec<_>>();
                assert_eq!(mine.len(), 1, "{export}");
                assert!(mine[0]["content"].as_str().unwrap().contains("in my words"));
                let mut may = held.as_object().unwrap().clone();
                may.remove("gone");
                if !sees {
                    may.remove("shut");
                }
                let given = mine[0].get("trovato:fields").cloned();
                // A comment with nothing to show says nothing of fields.
                assert_eq!(given, (!may.is_empty()).then_some(Value::Object(may)));
            }
        }
    });
}

/// A link in the export leads nowhere the person may not go, as on the comment's
/// page: one to an item they may not open is left out with its text, one they may
/// open stays as it is stored. What a reference names is the id the page's own
/// data give, seen or not. Both as the API gives the comment to the same person.
#[test]
fn a_persons_export_has_no_link_to_an_item_they_may_not_open() {
    run_test(async {
        let app = shared_app().await;
        let target = host_type(app, None).await;
        let field = |name: &str, kind: Value, many: bool| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": if many { -1 } else { 1 }, "settings": {} })
        };
        let added = [
            field("links", json!("Link"), true),
            field("link", json!("Link"), false),
            field("near", json!({ "RecordReference": target }), false),
        ];
        let comments = comment_type(app, &added).await;
        let host = host_of(app, &host_type(app, Some(&comments)).await, "bg11p10 said").await;
        let open = host_of(app, &target, "bg11p10 open").await;
        let shut = host_of(app, &target, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let shown = json!({ "target_item": open, "title": "Open to all" });
        let bare = json!({ "target_item": open });
        let secret = json!({ "target_item": shut, "title": "Merger with Acme" });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        let gone = json!({ "target_item": Uuid::now_v7(), "title": "Long gone" });
        let mut held = COMMENTER.to_vec();
        held.push("view any content");
        for (permissions, opens) in [(COMMENTER, false), (held.as_slice(), true)] {
            let (who, cookies) = account(app, "bg11p10-links", permissions).await;
            let id = common::comments::Seed::new(host, who, "in my words")
                .store(&app.db)
                .await;
            sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                .bind(id)
                .bind(&comments)
                .bind(
                    json!({ "links": [shown, secret, bare, away, gone], "link": secret,
                              "near": shut }),
                )
                .execute(&app.db)
                .await
                .unwrap();
            let export = get(app, &cookies, "/user/data-export.json").await;
            assert_eq!(export.status, StatusCode::OK, "{}", export.html);
            let export = export.json();
            let given = &export["comments"][0]["trovato:fields"];
            let expected = if opens {
                json!({ "links": [shown, secret, bare, away], "link": secret, "near": shut })
            } else {
                json!({ "links": [shown, bare, away], "near": shut })
            };
            assert_eq!(given, &expected);
            let api = get(app, &cookies, &format!("/api/v1/item/{host}/comments")).await;
            let api = api.json().to_string();
            assert!(api.contains(&expected.to_string()), "{expected}: {api}");
        }
    });
}

/// A tag in a comment is drawn wherever the comment is, in an item that shows it
/// through a lens too, and one of a vocabulary its viewer may not read is not.
#[test]
fn a_comment_drawn_inside_an_item_shows_its_tags() {
    use trovato_kernel::display::{lens::LensConfig, store};
    run_test(async {
        let app = shared_app().await;
        let mark = suffix();
        let (words, theirs) = (format!("bg11p10_w{mark}"), format!("bg11p10_t{mark}"));
        sqlx::query(
            "INSERT INTO category (id, label, owner_type, owner_id) \
             VALUES ($1, 'Words', NULL, NULL), ($2, 'Theirs', 'nobodys_club', '1')",
        )
        .bind(&words)
        .bind(&theirs)
        .execute(&app.db)
        .await
        .unwrap();
        let (pool, made) = (app.db.clone(), vec![words.clone(), theirs.clone()]);
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM category_tag WHERE category_id = ANY($1)",
                "DELETE FROM category WHERE id = ANY($1)",
            ] {
                let _ = sqlx::query(sql).bind(&made).execute(&pool).await;
            }
        });
        let mut tags = Vec::new();
        for (category, label) in [(&words, "Regattas"), (&theirs, "Mutiny")] {
            let tag = trovato_kernel::models::Tag::create(
                &app.db,
                trovato_kernel::models::CreateTag {
                    category_id: category.clone(),
                    label: format!("{label} {mark}"),
                    description: None,
                    slug: None,
                    weight: Some(0),
                    parent_ids: None,
                },
            )
            .await
            .expect("make a tag");
            tags.push(tag.id);
        }
        let of = |name: &str, category: &str| {
            json!({ "field_name": name, "field_type": { "CategoryReference": category },
                    "label": name, "required": false, "cardinality": -1, "settings": {} })
        };
        let comments = comment_type(app, &[of("topics", &words), of("whispers", &theirs)]).await;
        let host = host_of(
            app,
            &host_type(app, Some(&comments)).await,
            "bg11p10 tagged",
        )
        .await;
        let (who, _) = account(app, "bg11p10-tags", COMMENTER).await;
        let id = common::comments::Seed::new(host, who, "in my words")
            .store(&app.db)
            .await;
        sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
            .bind(id)
            .bind(&comments)
            .bind(json!({ "topics": [tags[0]], "whispers": [tags[1]] }))
            .execute(&app.db)
            .await
            .unwrap();
        // An item that quotes the comment, whole.
        let quoting = host_type(app, None).await;
        let quote = json!({ "field_name": "quote", "field_type": { "RecordReference": comments },
                            "label": "Quote", "required": false, "cardinality": 1, "settings": {} });
        app.state
            .content_types()
            .replace(&quoting, &quoting, None, json!({ "fields": [quote] }))
            .await
            .unwrap();
        let fields = app.state.content_types().get(&quoting).unwrap().fields;
        let config: LensConfig = serde_json::from_value(json!({ "fields": [
            { "field": "quote", "look": "reference_lens", "settings": { "lens": "full" } }
        ] }))
        .unwrap();
        store::save(&app.db, &quoting, "full", &config, &fields)
            .await
            .expect("store the lens")
            .expect("a lens the fields allow");
        let (pool, name) = (app.db.clone(), quoting.clone());
        defer_cleanup(move || async move {
            let _ = store::delete(&pool, &name, "full").await;
        });
        let item = host_of(app, &quoting, "bg11p10 quotes").await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({ "quote": id }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(item);
        let thread = page(app, "", &format!("/item/{host}")).await;
        let quoted = page(app, "", &format!("/item/{item}")).await;
        for (what, html) in [("the thread", article(&thread, id)), ("the item", &quoted)] {
            assert!(html.contains("in my words"), "{what}: {html}");
            assert!(html.contains(&format!("Regattas {mark}")), "{what}: {html}");
            assert!(!html.contains("Mutiny"), "{what}: {html}");
        }
    });
}

/// Every way a comment type can be given a field: from the screen, in one call, by a
/// file, as a whole and by a statement of anybody's. None takes a field that is no
/// link under a name the type ever used for one, whatever its comments hold, and each
/// says so. A link may have the name again, another field another name, and a type
/// made after this one is deleted has no names behind it.
#[test]
fn a_name_a_comment_type_used_for_links_is_no_other_fields() {
    use trovato_kernel::config_storage::DirectConfigStorage;
    use trovato_kernel::config_storage::yaml::{export_config, import_config};
    run_test(async {
        let app = shared_app().await;
        let link = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                           "required": false, "cardinality": 1, "settings": {} });
        let comments = comment_type(app, &[link, text("free", "Free")]).await;
        let says = "The name see was used for links on this comment type. Choose another name \
                    for the new field.";
        let types = app.state.content_types();
        let storage = DirectConfigStorage::new(app.db.clone());
        let whole = tempfile::tempdir().unwrap();
        export_config(&storage, &app.db, whole.path(), false)
            .await
            .expect("export");
        let file = format!("item_type.{comments}.yml");
        let yaml = std::fs::read_to_string(whole.path().join(&file)).unwrap();
        // The type's file, with `see` as a field of `kind`.
        let import = async |kind: Value| {
            let mut entity: Value = serde_yml::from_str(&yaml).unwrap();
            let fields = entity.pointer_mut("/settings/fields").unwrap();
            for field in fields.as_array_mut().unwrap() {
                if field["field_name"] == json!("see") {
                    field["field_type"] = kind.clone();
                }
            }
            let dir = tempfile::tempdir().unwrap();
            let yaml = serde_yml::to_string(&entity).unwrap();
            std::fs::write(dir.path().join(&file), yaml).unwrap();
            let done = import_config(&storage, &app.db, dir.path(), false).await;
            types.reload_from_db().await.unwrap();
            done.map_or_else(|e| format!("{e:#}"), |_| String::new())
        };
        let boss = administrator(app).await;
        let screen = format!("/admin/structure/types/{comments}/fields");
        let has = async || {
            let row = ItemType::find_by_type(&app.db, &comments).await.unwrap();
            row.unwrap().settings["fields"]
                .to_string()
                .contains("\"see\"")
        };
        let plain = json!({ "Text": { "max_length": null } });
        let mut taken = Vec::new();
        let told = import(plain.clone()).await;
        if !told.contains(says) {
            taken.push(format!("a link made a text by a file: {told}"));
        }
        types.delete_field(&comments, "see").await.expect("delete");

        let form = submit(
            app,
            &boss,
            &screen,
            &format!("manage_fields_{comments}"),
            &format!("{screen}/add"),
            &[("label", "See"), ("name", "see"), ("field_type", "text")],
        )
        .await;
        if !form.html.contains(says) || has().await {
            taken.push(format!("the screen: {}", form.status));
            let _ = types.delete_field(&comments, "see").await;
        }
        let added = types.add_field(&comments, "see", "See", "integer").await;
        if !added.is_err_and(|e| e.to_string() == says) || has().await {
            taken.push("one call".to_string());
            let _ = types.delete_field(&comments, "see").await;
        }
        let told = import(plain).await;
        if !told.contains(says) || has().await {
            taken.push(format!("a file: {told}"));
            let _ = types.delete_field(&comments, "see").await;
        }
        let settings = comment_settings(&[text("see", "See")]);
        let replaced = types
            .replace(&comments, &comments, None, settings.clone())
            .await;
        if !replaced.is_err_and(|e| format!("{e:#}").contains(says)) || has().await {
            taken.push("the whole type".to_string());
            let _ = types.delete_field(&comments, "see").await;
        }
        let stored = sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(&comments)
            .bind(&settings)
            .execute(&app.db)
            .await;
        if !stored.is_err_and(|e| e.to_string().contains(says)) {
            taken.push("a statement".to_string());
        }
        assert!(taken.is_empty(), "{taken:#?}");

        types.reload_from_db().await.unwrap();
        types
            .add_field(&comments, "see", "See", "link")
            .await
            .expect("a link again");
        types
            .add_field(&comments, "other", "Other", "text")
            .await
            .expect("another name");
        types
            .update_field(&comments, "free", "Freed", false, 1)
            .await
            .expect("another label");

        // The type goes from everywhere, and its names with it.
        for sql in [
            "DELETE FROM site_item_type WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            sqlx::query(sql)
                .bind(&comments)
                .execute(&app.db)
                .await
                .unwrap();
        }
        ItemType::upsert(
            &app.db,
            CreateItemType {
                type_name: comments.clone(),
                label: comments.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Subject".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: "comment".to_string(),
            },
        )
        .await
        .expect("a new type of the name");
    });
}

/// A background export gives of the links in its rows what the page gives the same
/// viewer: none to an item they may not open, in a column or in the whole of the
/// fields, of content and of comments.
#[test]
fn a_background_export_gives_no_link_to_an_item_its_viewer_may_not_open() {
    run_test(async {
        let app = shared_app().await;
        let link = |name: &str| {
            json!({ "field_name": name, "field_type": "Link", "label": name, "required": false,
                    "cardinality": 1, "settings": {} })
        };
        let comments = comment_type(app, &[link("see"), link("open")]).await;
        let content = host_type(app, Some(&comments)).await;
        app.state
            .content_types()
            .replace(
                &content,
                &content,
                None,
                json!({ "comment_type": comments, "comment_mode": "open",
                        "fields": [link("see"), link("open")] }),
            )
            .await
            .unwrap();
        let host = host_of(app, &content, "bg11p10 exported").await;
        let shut = host_of(app, &host_type(app, None).await, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let id = common::comments::Seed::new(host, Uuid::nil(), "said")
            .store(&app.db)
            .await;
        let held = json!({ "see": { "target_item": shut, "title": "Merger with Acme" },
                           "open": { "target_item": host, "title": "Open to all" } });
        for (item, item_type) in [(host, &content), (id, &comments)] {
            sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                .bind(item)
                .bind(item_type)
                .bind(&held)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let gathers = app.state.gather();
        let mut told = Vec::new();
        for (kind, item_type) in [("content", &content), ("comment", &comments)] {
            for fields in [
                json!([]),
                json!([{ "field_name": "id" }, { "field_name": "fields" }]),
                json!([{ "field_name": "id" }, { "field_name": "fields.see" },
                       { "field_name": "fields.open" }]),
            ] {
                let definition = serde_json::from_value(json!({
                    "base_table": "item", "kinds": [kind], "item_type": item_type,
                    "fields": fields }))
                .unwrap();
                let reads = vec!["access content".to_string()];
                let reader = UserContext::authenticated(Uuid::now_v7(), reads);
                for (viewer, opens) in [(reader, false), (admin(), true)] {
                    let context = trovato_kernel::gather::QueryContext {
                        viewer: Some(viewer),
                        ..Default::default()
                    };
                    let plan = gathers
                        .prepare_export(&definition, &context)
                        .await
                        .unwrap_or_else(|e| panic!("{kind}: {e:?}"));
                    let window = gathers.export_window(&plan, None, 10).await.unwrap();
                    assert_eq!(window.rows.len(), 1, "{kind}: {window:?}");
                    let row = window.rows[0].to_string();
                    assert!(row.contains("Open to all"), "{kind}, {fields}: {row}");
                    let holds = row.contains("Merger") || row.contains(&shut.to_string());
                    if holds != opens {
                        told.push(format!("{kind}, {fields}, may open {opens}: {row}"));
                    }
                }
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// Nobody loses a link they are not shown by saving a comment, whichever way they
/// save it, and nobody is told of it: a field left out or cleared stays as it is, the
/// edit form holds neither the item nor the text, also in a field that has to be
/// filled in, and who may not change the field gets the same answer as where nothing
/// is stored. A value given takes the place of the link. Who may open the item sees
/// the link and clears it, and content is saved as it was.
#[test]
fn a_save_of_a_comment_keeps_the_links_its_writer_is_not_shown() {
    use trovato_kernel::content::field_limits::FieldLimits;
    run_test(async {
        let app = shared_app().await;
        let link = |name: &str, required: bool| {
            json!({ "field_name": name, "field_type": "Link", "label": name, "required": required,
                    "cardinality": 1, "settings": {} })
        };
        let fields = [link("see", false), link("must", true), text("note", "Note")];
        let comments = comment_type(app, &fields).await;
        let host = host_of(app, &host_type(app, Some(&comments)).await, "bg11p10 kept").await;
        let target = host_type(app, None).await;
        let shut = host_of(app, &target, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let (who, cookies) = account(app, "bg11p10-keep", COMMENTER).await;
        let raw = common::tool_token(app, who).await;
        let id = common::comments::Seed::new(host, who, "said")
            .store(&app.db)
            .await;
        let secret = json!({ "target_item": shut, "title": "Merger with Acme" });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        let gone = json!({ "target_item": Uuid::now_v7(), "title": "Long gone" });
        let read = async || -> Value {
            sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let reset = async |see: Option<&Value>| {
            let mut fields = json!({ "must": secret, "note": "first" });
            if let Some(see) = see {
                fields["see"] = see.clone();
            }
            sqlx::query("UPDATE item SET type = $2, fields = (fields - 'see') || $3 WHERE id = $1")
                .bind(id)
                .bind(&comments)
                .bind(fields)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(id);
        };
        let body = json!({ "value": "said", "format": "plain_text" });
        let uri = format!("/api/v1/comment/{id}");
        let edit = format!("/comment/{id}/edit");
        // Send `sent` by `door`: the answer's status.
        let save = async |door: &str, sent: &Value| {
            let mut fields = sent.clone();
            if door == "the API" {
                let change = json!({ "fields": fields });
                return send_json(app, &cookies, "PUT", &uri, &change).await.status;
            }
            fields["body"] = body.clone();
            let input = json!({ "id": id, "fields": fields });
            common::call_tool(app, &raw, "item_update", input).await.0
        };
        const DOORS: [&str; 2] = ["the API", "the tool"];
        let mut lost = Vec::new();
        // A field holds one link. A list, which only a caller of the database can
        // store, is left as it is whatever is sent.
        let list = json!([away, secret]);
        let cases = [
            ("left out", &secret, json!({}), &secret),
            ("cleared", &secret, json!({ "see": null }), &secret),
            ("another", &secret, json!({ "see": away }), &away),
            ("a list, another", &list, json!({ "see": away }), &list),
            (
                "one that leads nowhere",
                &gone,
                json!({ "see": away }),
                &away,
            ),
        ];
        for (what, stored, mut sent, expected) in cases {
            sent["note"] = json!("second");
            for door in DOORS {
                reset(Some(stored)).await;
                let status = save(door, &sent).await;
                let now = read().await;
                let kept = (&now["see"], &now["must"]) == (expected, &secret);
                if status != StatusCode::OK || now["note"] != json!("second") || !kept {
                    lost.push(format!("{what}, {door}: {status} {now}"));
                }
            }
        }
        reset(Some(&secret)).await;
        let html = page(app, &cookies, &edit).await;
        for told in [shut.to_string().as_str(), "Merger with Acme"] {
            if html.contains(told) {
                lost.push(format!("the form holds {told}"));
            }
        }
        let pairs = [("body", "said"), ("note", "second")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let now = read().await;
        if answer.status != StatusCode::SEE_OTHER
            || [&now["see"], &now["must"], &now["note"]] != [&secret, &secret, &json!("second")]
        {
            lost.push(format!("the form untouched: {} {now}", answer.html));
        }

        // Who may see the field and not change it is told nothing either.
        let shut_to_change = FieldLimits {
            view: false,
            edit: true,
        };
        let types = app.state.content_types();
        types
            .set_field_limits(&comments, &[("see".to_string(), shut_to_change)])
            .await
            .expect("limit the field");
        for sent in [json!({ "see": null }), json!({ "see": [] })] {
            for door in DOORS {
                let mut told = Vec::new();
                for stored in [Some(&secret), None] {
                    reset(stored).await;
                    told.push(save(door, &sent).await);
                }
                if told[0] != told[1] {
                    lost.push(format!("{sent}, {door}: {told:?}"));
                }
            }
        }
        types
            .set_field_limits(&comments, &[("see".to_string(), FieldLimits::default())])
            .await
            .expect("open the field");
        assert!(lost.is_empty(), "{lost:#?}");

        // Who is shown the link takes it away.
        reset(Some(&secret)).await;
        let boss = administrator(app).await;
        let html = page(app, &boss, &edit).await;
        assert!(html.contains("Merger with Acme"), "{html}");
        let address = format!("/item/{shut}");
        let pairs = [
            ("body", "said"),
            ("must", &address),
            ("must_title", "Merger with Acme"),
        ];
        let answer = submit(app, &boss, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let now = read().await;
        assert_eq!((now.get("see"), &now["must"]), (None, &secret));

        // Content is saved as it is sent.
        let content = host_type(app, None).await;
        types
            .replace(
                &content,
                &content,
                None,
                json!({ "fields": [link("see", false)] }),
            )
            .await
            .unwrap();
        let gated = app
            .state
            .items()
            .gate_field_writes(
                &UserContext::anonymous(),
                &content,
                Some(&json!({})),
                Some(&json!({ "see": secret })),
            )
            .await
            .unwrap_or_else(|_| panic!("content"));
        assert_eq!(gated, Some(json!({})));
    });
}

/// A comment type with the Link field `see` and the texts `note` and `why`, under
/// `rules`; a comment of an account on an item of its own; and an unpublished item the
/// account may not open.
struct Linked {
    comments: String,
    who: Uuid,
    cookies: String,
    comment: Uuid,
    shut: Uuid,
    link: Value,
}

impl Linked {
    async fn new(app: &TestApp, rules: Value, more: &[&str]) -> Self {
        let see = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                          "required": false, "cardinality": 1, "settings": {} });
        let fields = [see, text("note", "Note"), text("why", "Why")];
        let comments = comment_type(app, &fields).await;
        let mut settings = comment_settings(&fields);
        settings["rules"] = rules;
        app.state
            .content_types()
            .replace(&comments, &comments, None, settings)
            .await
            .expect("the rules");
        let host = host_of(
            app,
            &host_type(app, Some(&comments)).await,
            "bg11p10 linked",
        )
        .await;
        let shut = host_of(app, &host_type(app, None).await, "bg11p10 shut").await;
        let held: Vec<&str> = COMMENTER.iter().chain(more).copied().collect();
        let (who, cookies) = account(app, "bg11p10-linked", &held).await;
        let comment = common::comments::Seed::new(host, who, "said")
            .store(&app.db)
            .await;
        let linked = Self {
            comments,
            who,
            cookies,
            comment,
            shut,
            link: json!({ "target_item": shut, "title": "Merger with Acme" }),
        };
        linked.publish(app, 0).await;
        linked
    }

    /// Show the item the link names to everybody, or to nobody.
    async fn publish(&self, app: &TestApp, status: i16) {
        let status = serde_json::from_value(json!({ "status": status })).unwrap();
        let items = app.state.items();
        items.update(self.shut, status, &admin()).await.unwrap();
    }

    /// Store `extra` beside the comment's text, and nothing else.
    async fn hold(&self, app: &TestApp, extra: Value) {
        sqlx::query(
            "UPDATE item SET type = $2, \
             fields = jsonb_build_object('body', fields -> 'body') || $3 WHERE id = $1",
        )
        .bind(self.comment)
        .bind(&self.comments)
        .bind(extra)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.items().invalidate(self.comment);
    }

    /// Run `save`, and store `extra` in the comment once it waits for the comment's
    /// row: after it was judged, before it is written.
    async fn meanwhile<T>(&self, app: &TestApp, extra: Value, save: impl Future<Output = T>) -> T {
        let mut other = app.db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "UPDATE item SET fields = fields || $2 WHERE id = $1 RETURNING pg_backend_pid()",
        )
        .bind(self.comment)
        .bind(extra)
        .fetch_one(&mut *other)
        .await
        .unwrap();
        let done = std::cell::Cell::new(false);
        let save = async {
            let answer = save.await;
            done.set(true);
            answer
        };
        let store = async {
            loop {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(holder)
                .fetch_one(&app.db)
                .await
                .unwrap();
                if waits {
                    break;
                }
                assert!(!done.get(), "the save waits for the comment");
                tokio::task::yield_now().await;
            }
            other.commit().await.unwrap();
        };
        tokio::join!(save, store).0
    }

    async fn fields(&self, app: &TestApp) -> Value {
        sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(self.comment)
            .fetch_one(&app.db)
            .await
            .unwrap()
    }
}

/// A link that was not shown when a form was drawn stays when the form is saved as it
/// was drawn, though its writer may open the item by then: from the comment's own form
/// and the moderator's, also when the form came back with an error in between. The form
/// drawn next shows the link, and then clearing it takes it away.
#[test]
fn a_link_shown_only_after_the_form_was_drawn_is_not_cleared_by_it() {
    run_test(async {
        let app = shared_app().await;
        let s = Linked::new(
            app,
            json!([]),
            &["administer comments", "access administration"],
        )
        .await;
        let own = format!("/comment/{}/edit", s.comment);
        let moderate = format!("/admin/content/comments/{}/edit", s.comment);
        let post = async |uri: &str, form: &str, html: &str, pairs: &[(&str, &str)]| {
            let body = encoded(common::form_fields(html, form), pairs);
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                .body(Body::from(body))
                .unwrap();
            send(app, &s.cookies, request).await
        };
        let untouched = [
            ("body", "said"),
            ("note", "n"),
            ("see", ""),
            ("see_title", ""),
            ("status", "1"),
        ];
        let long = "x".repeat(400);
        let wrong = [("subject", long.as_str()), ("see", ""), ("status", "1")];
        let types = app.state.content_types();
        let require = async |required: bool| {
            let done = types.update_field(&s.comments, "see", "See", required, 1);
            done.await.expect("required or not");
        };
        let mut lost = Vec::new();
        for (uri, form) in [(&own, "comment_edit"), (&moderate, "comment_edit_form")] {
            for (refused_first, required) in [(false, false), (true, false), (false, true)] {
                require(required).await;
                s.publish(app, 0).await;
                s.hold(app, json!({ "see": s.link })).await;
                let mut html = page(app, &s.cookies, uri).await;
                assert!(!html.contains(&s.shut.to_string()), "{html}");
                s.publish(app, 1).await;
                if refused_first {
                    html = post(uri, form, &html, &wrong).await.html;
                    assert!(common::form_in(&html, form).is_some(), "{html}");
                }
                let status = post(uri, form, &html, &untouched).await.status;
                let now = s.fields(app).await;
                let saved = status == StatusCode::SEE_OTHER && now["note"] == json!("n");
                if !saved || now["see"] != s.link {
                    lost.push(format!(
                        "{form}, refused first {refused_first}, required {required}: {status} {now}"
                    ));
                }
            }
            require(false).await;
            s.hold(app, json!({ "see": s.link })).await;
            let html = page(app, &s.cookies, uri).await;
            assert!(html.contains("Merger with Acme"), "{html}");
            let answer = post(uri, form, &html, &untouched).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
            assert_eq!(s.fields(app).await.get("see"), None, "{form}");
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// What a form `drawn` posts by itself, with `token` in place of its own: one is good for
/// one submission, and a session keeps few.
fn renewed(drawn: &str, token: &str) -> String {
    let kept = drawn.split('&').filter(|pair| !pair.starts_with("_token="));
    let token = format!("_token={token}");
    kept.chain([token.as_str()]).collect::<Vec<_>>().join("&")
}

/// The tokens the page `html` was given, for its forms and its scripts.
fn tokens_in(html: &str) -> Vec<String> {
    [r#"name="_token" value=""#, r#"name="csrf-token" content=""#]
        .iter()
        .flat_map(|before| html.split(before).skip(1))
        .filter_map(|rest| Some(rest.split_once('"')?.0.to_string()))
        .collect()
}

/// What a save by either edit form does to a Link, by every case there is. The form was
/// drawn showing the link A to an item, or none (none was stored, or its item was
/// hidden); since then the comment came to hold none, A or another link B; and the items
/// of both are open to the writer, hidden from them or gone. Every save succeeds and
/// stores the rest of the form. What the comment then holds in the field:
///
/// | drawn | posted                             | stored after the save               |
/// |-------|------------------------------------|-------------------------------------|
/// | none  | untouched                          | what it held                        |
/// | none  | no address, a text, the box ticked | what it held                        |
/// | none  | no address, the box ticked         | what it held                        |
/// | A     | untouched                          | what it held                        |
/// | A     | another text                       | A with that text, always            |
/// | A     | emptied                            | none if it held A and A is open,    |
/// |       |                                    | else what it held                   |
/// | any   | a new address                      | the new address                     |
/// | any   | a new address, then the field is   | what it held                        |
/// |       | hidden by its condition            |                                     |
///
/// While the items are hidden or gone, nothing the writer is answered, by the save or by
/// the form drawn again with an error, differs by which of the two it is or by what the
/// comment holds.
#[test]
fn a_link_is_saved_right_whatever_the_edit_form_showed_and_the_comment_holds() {
    run_test(async {
        let app = shared_app().await;
        // At once, each with an account, a comment and items of its own: half the time
        // is spent waiting for the database.
        let (own, own_shown, moderation, moderation_shown) = tokio::join!(
            every_case(app, "comment_edit", false),
            every_case(app, "comment_edit", true),
            every_case(app, "comment_edit_form", false),
            every_case(app, "comment_edit_form", true),
        );
        let wrong = [own, own_shown, moderation, moderation_shown].concat();
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// The cases of the edit form `form` drawn with the link A `shown` or with none: what
/// went wrong in them.
async fn every_case(app: &TestApp, form: &str, shown: bool) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    // The link is asked for while there is no reason.
    let mut see = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                              "required": false, "cardinality": 1, "settings": {} });
    see["settings"]["visible_when"] = json!({ "field": "why", "equals": "" });
    let fields = [see, text("note", "Note"), text("why", "Why")];
    let types = app.state.content_types();
    types
        .replace(&s.comments, &s.comments, None, comment_settings(&fields))
        .await
        .expect("the condition");
    let other = host_of(app, &host_type(app, None).await, "bg11p10 other").await;
    let items = app.state.items();
    let open = async |status: i16| {
        s.publish(app, status).await;
        let status = serde_json::from_value(json!({ "status": status })).unwrap();
        items.update(other, status, &admin()).await.unwrap();
    };
    let a = s.link.clone();
    let b = json!({ "target_item": other, "title": "Newer" });
    let address = format!("/item/{}", s.shut);
    let fresh = "https://example.com/mine";
    let holding = |link: &Value| match link {
        Value::Null => json!({}),
        link => json!({ "see": link }),
    };
    let post = async |uri: &str, sent: String, pairs: &[(&str, &str)]| {
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", common::test_ip_for(&s.cookies))
            .body(Body::from(encoded(sent, pairs)))
            .unwrap();
        send(app, &s.cookies, request).await
    };

    let token = regex::Regex::new("<meta name=\"csrf-token\"[^>]*>").unwrap();

    // Every form is drawn first, and posted for each case: what the server keeps of
    // it stays as it was.
    let path = match form {
        "comment_edit" => format!("/comment/{}/edit", s.comment),
        _ => format!("/admin/content/comments/{}/edit", s.comment),
    };
    let mut cases = Vec::new();
    open(i16::from(shown)).await;
    for held in [&Value::Null, &a, &b] {
        // Shown none: there was none, or the one there is was hidden.
        s.hold(app, holding(if shown { &a } else { held })).await;
        let html = page(app, &s.cookies, &path).await;
        assert_eq!(html.contains(&s.shut.to_string()), shown, "{html}");
        assert!(!html.contains(&other.to_string()), "{html}");
        let drawn = common::form_fields(&html, form);
        for posted in ["untouched", "text", "emptied", "new", "condition"] {
            cases.push((held, posted, drawn.clone()));
        }
    }

    let mut wrong = Vec::new();
    // What a writer who may open neither item was answered, by what they did.
    let mut told: Vec<(String, String, [String; 2])> = Vec::new();
    let long = "x".repeat(400);
    // Those of the last page: a session forgets the oldest.
    let mut tokens: Vec<String> = Vec::new();
    // An item the form did not show is named by no answer.
    let names = [
        (s.shut.to_string(), "Merger with Acme"),
        (other.to_string(), "Newer"),
    ];
    let named = |html: &str, shown: bool| {
        let mut unshown = names.iter().skip(usize::from(shown));
        unshown.any(|(id, title)| html.contains(id) || html.contains(title))
    };
    for now in ["open", "hidden", "gone"] {
        match now {
            "open" => open(1).await,
            "hidden" => open(0).await,
            _ => {
                for id in [s.shut, other] {
                    assert!(items.delete(id, &admin()).await.unwrap());
                }
            }
        }
        for (held, posted, fields) in &cases {
            let drawn = if shown {
                (address.as_str(), "Merger with Acme")
            } else {
                ("", "")
            };
            let (see, title, tab) = match (*posted, shown) {
                ("untouched", _) => (drawn.0, drawn.1, false),
                ("text", _) => (drawn.0, "Another text", !shown),
                ("emptied", _) => ("", "", !shown),
                _ => (fresh, "Mine", false),
            };
            let why = if *posted == "condition" { "hide" } else { "" };
            let mut pairs = vec![
                ("body", "said"),
                ("note", "n"),
                ("why", why),
                ("see", see),
                ("see_title", title),
                ("status", "1"),
            ];
            if tab {
                pairs.push(("see_new_tab", "1"));
            }
            let expected = match (*posted, shown) {
                ("text", true) => &json!({ "target_item": s.shut, "title": "Another text" }),
                ("emptied", true) if now == "open" && **held == a => &Value::Null,
                ("new", _) => &json!({ "uri": fresh, "title": "Mine" }),
                _ => *held,
            };

            let case = format!("{form}, shown {shown}, {posted}");
            s.hold(app, holding(held)).await;
            if tokens.is_empty() {
                tokens = tokens_in(&page(app, &s.cookies, &path).await);
            }
            let mut told_again = String::new();
            if now != "open" {
                let mut refused = pairs.clone();
                refused.push(("subject", &long));
                let sent = renewed(fields, &tokens.pop().expect("a token"));
                let html = post(&path, sent, &refused).await.html;
                assert!(common::form_in(&html, form).is_some(), "{html}");
                if named(&html, shown) {
                    wrong.push(format!("{case}, holds {held}, {now}: drawn again: {html}"));
                }
                tokens = tokens_in(&html);
                told_again = token.replace(&settled(&html, &[]), "").into_owned();
            }
            let sent = renewed(fields, &tokens.pop().expect("a token"));
            let answer = post(&path, sent, &pairs).await;
            if named(&format!("{} {}", answer.location, answer.html), shown) {
                wrong.push(format!("{case}, holds {held}, {now}: {}", answer.location));
            }
            let after = s.fields(app).await;
            if answer.status != StatusCode::SEE_OTHER
                || after["note"] != json!("n")
                || after["see"] != *expected
            {
                wrong.push(format!(
                    "{case}, holds {held}, {now}: {} {after}",
                    answer.status
                ));
            }
            if now != "open" {
                let saved = format!("{} {} {}", answer.status, answer.location, answer.html);
                let answers = [told_again, saved];
                match told.iter().find(|(like, ..)| *like == case) {
                    None => told.push((case, format!("{held}, {now}"), answers)),
                    Some((_, first, like)) if *like != answers => {
                        let lines = answers.iter().flat_map(|a| a.lines());
                        let mut like = like.iter().flat_map(|a| a.lines());
                        let line = lines.zip(&mut like).find(|(line, like)| line != like);
                        wrong.push(format!(
                            "{case}: {held}, {now} is not answered as {first}: {line:?}"
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    wrong
}

/// An edit form posted again, with a token that is still good, is compared with what it
/// showed when it was drawn: the link it showed is never stored as an address, whatever
/// was saved in between and whether its item is still open to the writer. Posted as it
/// is, with the token its first save spent, it is refused.
#[test]
fn an_edit_form_posted_again_stores_no_address_for_the_link_it_showed() {
    run_test(async {
        let app = shared_app().await;
        let (own, moderation) = tokio::join!(
            posted_again(app, "comment_edit"),
            posted_again(app, "comment_edit_form"),
        );
        let wrong = [own, moderation].concat();
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// What the edit form `form` stores wrongly when it is posted again.
async fn posted_again(app: &TestApp, form: &str) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    let path = match form {
        "comment_edit" => format!("/comment/{}/edit", s.comment),
        _ => format!("/admin/content/comments/{}/edit", s.comment),
    };
    let address = format!("/item/{}", s.shut);
    let shown = (address.as_str(), "Merger with Acme");
    let text = (address.as_str(), "Another text");
    let mine = ("https://example.com/mine", "Mine");
    let none = ("", "");
    let my_link = json!({ "uri": mine.0, "title": mine.1 });
    let renamed = json!({ "target_item": s.shut, "title": text.1 });
    let mut wrong = Vec::new();
    let post = async |sent: &str, (see, title): (&str, &str)| {
        let pairs = [
            ("body", "said"),
            ("see", see),
            ("see_title", title),
            ("status", "1"),
        ];
        let request = Request::post(&path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", common::test_ip_for(&s.cookies))
            .body(Body::from(encoded(sent.to_string(), &pairs)))
            .unwrap();
        let status = send(app, &s.cookies, request).await.status;
        (status, s.fields(app).await["see"].clone())
    };
    for later in [1, 0] {
        for (first, then, expected) in [
            (mine, shown, &my_link),
            (none, shown, &Value::Null),
            (text, shown, &renamed),
            (mine, text, &renamed),
            (none, text, &renamed),
        ] {
            s.publish(app, 1).await;
            s.hold(app, json!({ "see": s.link })).await;
            let html = page(app, &s.cookies, &path).await;
            let drawn = common::form_fields(&html, form);
            assert_eq!(post(&drawn, first).await.0, StatusCode::SEE_OTHER);
            s.publish(app, later).await;
            let spent = post(&drawn, then).await.0;
            assert_eq!(spent, StatusCode::BAD_REQUEST, "{form}");
            let html = page(app, &s.cookies, &path).await;
            let again = renewed(&drawn, &tokens_in(&html)[0]);
            let (status, now) = post(&again, then).await;
            if status != StatusCode::SEE_OTHER || now != *expected {
                wrong.push(format!(
                    "{form}, {later}, {first:?} then {then:?}: {status} {now}"
                ));
            }
        }
    }
    wrong
}

/// What an edit form showed counts for its own comment alone: posted to another one, it
/// changes no field there, so no link to an item hidden or gone gets there.
#[test]
fn an_edit_form_posted_to_another_comment_gives_it_no_link() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        let host: Uuid = sqlx::query_scalar("SELECT host_id FROM item WHERE id = $1")
            .bind(s.comment)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let other = Linked {
            comments: s.comments.clone(),
            cookies: s.cookies.clone(),
            link: s.link.clone(),
            comment: common::comments::Seed::new(host, s.who, "other")
                .store(&app.db)
                .await,
            ..s
        };
        let address = format!("/item/{}", s.shut);
        s.hold(app, json!({ "see": s.link })).await;
        s.publish(app, 1).await;
        let mut forms = Vec::new();
        for (before, after, form) in [
            ("/comment", "edit", "comment_edit"),
            ("/admin/content/comments", "edit", "comment_edit_form"),
        ] {
            let html = page(app, &s.cookies, &format!("{before}/{}/{after}", s.comment)).await;
            assert!(html.contains(&s.shut.to_string()), "{html}");
            let to = format!("{before}/{}/{after}", other.comment);
            forms.push((to, form, common::form_fields(&html, form)));
        }
        let mut wrong = Vec::new();
        for now in ["hidden", "gone"] {
            if now == "hidden" {
                s.publish(app, 0).await;
            } else {
                let gone = app.state.items().delete(s.shut, &admin()).await.unwrap();
                assert!(gone);
            }
            for (to, form, drawn) in &forms {
                other.hold(app, json!({})).await;
                let html = page(app, &s.cookies, to).await;
                let sent = renewed(drawn, &tokens_in(&html)[0]);
                let pairs = [
                    ("body", "again"),
                    ("see", address.as_str()),
                    ("see_title", "Another text"),
                    ("status", "1"),
                ];
                let request = Request::post(to)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                    .body(Body::from(encoded(sent, &pairs)))
                    .unwrap();
                let status = send(app, &s.cookies, request).await.status;
                let holds = other.fields(app).await;
                if status != StatusCode::SEE_OTHER
                    || holds["body"]["value"] != json!("again")
                    || holds.get("see").is_some()
                {
                    wrong.push(format!("{form}, {now}: {status} {holds}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// No answer to a save says that a comment holds a link its writer may not open: the
/// rules across fields judge what the writer sees, and the link sent as it is stored is
/// a guess like any other. A comment such a rule would refuse as it is stays editable.
#[test]
fn no_answer_to_a_save_tells_of_a_hidden_link() {
    use trovato_kernel::content::field_limits::FieldLimits;
    run_test(async {
        let app = shared_app().await;
        let rules = json!([
            { "at_least_one": ["note", "see"] },
            { "required_when": { "field": "why",
                                 "when": { "field": "see", "not_empty": true } } },
        ]);
        let s = Linked::new(app, rules, &[]).await;
        let raw = common::tool_token(app, s.who).await;
        let uri = format!("/api/v1/comment/{}", s.comment);
        let edit = format!("/comment/{}/edit", s.comment);
        // The comment holds `held`, with the hidden link and without it: what each
        // door answers to `sent`.
        let answers = async |s: &Linked, door: &str, held: &Value, sent: &Value| {
            let mut told = Vec::new();
            for with in [true, false] {
                let mut held = held.clone();
                if with {
                    held["see"] = s.link.clone();
                }
                s.hold(app, held).await;
                let mut sent = sent.clone();
                let status = match door {
                    "the API" => {
                        let change = json!({ "fields": sent });
                        let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                        answer.status
                    }
                    "the form" => {
                        let text = |name: &str| sent[name].as_str().unwrap_or_default().to_string();
                        let (note, why) = (text("note"), text("why"));
                        let pairs = [("body", "said"), ("note", &note), ("why", &why)];
                        let answer =
                            submit(app, &s.cookies, &edit, "comment_edit", &edit, &pairs).await;
                        answer.status
                    }
                    _ => {
                        sent["body"] = json!({ "value": "said", "format": "plain_text" });
                        let input = json!({ "id": s.comment, "fields": sent });
                        common::call_tool(app, &raw, "item_update", input).await.0
                    }
                };
                if with && sent.get("see").is_none() {
                    assert_eq!(s.fields(app).await["see"], s.link, "{door}: {sent}");
                }
                told.push(status);
            }
            told
        };
        let mut told = Vec::new();
        for door in ["the API", "the form", "the tool"] {
            for (held, sent, saves) in [
                // The last value the writer sees goes.
                (
                    json!({ "note": "a" }),
                    json!({ "note": null, "why": "b" }),
                    false,
                ),
                // Nothing to give a reason for, as far as they see.
                (
                    json!({ "note": "a", "why": "b" }),
                    json!({ "note": "a", "why": null }),
                    true,
                ),
            ] {
                let two = answers(&s, door, &held, &sent).await;
                let saved = |s: &StatusCode| *s == StatusCode::OK || *s == StatusCode::SEE_OTHER;
                if two[0] != two[1] || saved(&two[0]) != saves {
                    told.push(format!("{door}, {held} to {sent}: {two:?}"));
                }
            }
            // Refused by a rule as it stands: it is saved for another field's change.
            let two = answers(&s, door, &json!({}), &json!({ "why": "c" })).await;
            if two[0] != two[1] {
                told.push(format!("{door}, a reason alone: {two:?}"));
            }
        }
        s.hold(app, json!({ "see": s.link })).await;
        let answer = send_json(app, &s.cookies, "PUT", &uri, &json!({ "body": "more" })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);

        // The link itself, sent as a guess: judged as a new one, there or not, and
        // also when its item is gone, which a new link may not name.
        let gone = json!({ "target_item": Uuid::now_v7(), "title": "Gone" });
        for link in [s.link.clone(), gone] {
            let guessed = Linked {
                link,
                comments: s.comments.clone(),
                cookies: s.cookies.clone(),
                ..s
            };
            for (held, sent) in [
                (json!({ "note": "a" }), json!({ "note": null, "why": "b" })),
                (json!({ "note": "a", "why": "b" }), json!({ "why": null })),
                (json!({ "note": "a" }), json!({ "why": "c" })),
            ] {
                let mut sent = sent;
                sent["see"] = guessed.link.clone();
                for door in ["the API", "the tool"] {
                    let two = answers(&guessed, door, &held, &sent).await;
                    if two[0] != two[1] {
                        told.push(format!("{door}, guess {held} to {sent}: {two:?}"));
                    }
                }
            }
        }

        // Who may see the field and not change it.
        let fixed = FieldLimits {
            view: false,
            edit: true,
        };
        app.state
            .content_types()
            .set_field_limits(&s.comments, &[("see".to_string(), fixed)])
            .await
            .expect("limit the field");
        let guess = json!({ "note": "a", "see": s.link });
        let two = answers(&s, "the tool", &json!({ "note": "a" }), &guess).await;
        if two[0] != two[1] {
            told.push(format!("a guess: {two:?}"));
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// An empty value for a link the writer is not shown says nothing, whether one is
/// stored or not, and in whichever way it is written: every door saves the rest, and
/// the hidden link stays. A new comment may have one too.
#[test]
fn an_empty_link_is_answered_alike_with_a_hidden_link_and_without() {
    run_test(async {
        let app = shared_app().await;
        let (free, required) = tokio::join!(empty_links(app, false), empty_links(app, true));
        let told = [free, required].concat();
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// Where an empty value for a link that is `required` or not is answered wrongly.
async fn empty_links(app: &TestApp, required: bool) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    let raw = common::tool_token(app, s.who).await;
    let uri = format!("/api/v1/comment/{}", s.comment);
    let own = format!("/comment/{}/edit", s.comment);
    let moderate = format!("/admin/content/comments/{}/edit", s.comment);
    let empties = [
        json!(null),
        json!(""),
        json!({}),
        json!([]),
        json!({ "uri": " " }),
    ];
    let mut told = Vec::new();
    let types = app.state.content_types();
    let done = types.update_field(&s.comments, "see", "See", required, 1);
    done.await.expect("required or not");
    // The forms have one way to leave a field empty.
    let sent = empties
        .iter()
        .flat_map(|see| [("the API", see), ("the tool", see)])
        .chain([
            ("the form", &empties[1]),
            ("the moderation form", &empties[1]),
        ]);
    for (door, see) in sent {
        let mut two = Vec::new();
        for held in [json!({ "see": s.link }), json!({})] {
            s.hold(app, held.clone()).await;
            let status = match door {
                "the API" => {
                    let change = json!({ "fields": { "see": see, "note": "n" } });
                    let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                    answer.status
                }
                "the tool" => {
                    let body = json!({ "value": "said", "format": "plain_text" });
                    let fields = json!({ "body": body, "see": see, "note": "n" });
                    let input = json!({ "id": s.comment, "fields": fields });
                    common::call_tool(app, &raw, "item_update", input).await.0
                }
                _ => {
                    let (at, form) = match door {
                        "the form" => (&own, "comment_edit"),
                        _ => (&moderate, "comment_edit_form"),
                    };
                    let pairs = [
                        ("body", "said"),
                        ("note", "n"),
                        ("see", ""),
                        ("see_title", ""),
                        ("status", "1"),
                    ];
                    submit(app, &s.cookies, at, form, at, &pairs).await.status
                }
            };
            let now = s.fields(app).await;
            let saved = now["note"] == json!("n") && now.get("see") == held.get("see");
            two.push((status, saved));
        }
        if two[0] != two[1] || !two[0].1 {
            told.push(format!("{door}, required {required}, {see}: {two:?}"));
        }
    }
    // A new comment is asked for a field that has to be filled in.
    let host: Uuid = sqlx::query_scalar("SELECT host_id FROM item WHERE id = $1")
        .bind(s.comment)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let new = format!("/api/v1/item/{host}/comments");
    for see in &empties {
        let sent = json!({ "body": "new", "fields": { "see": see } });
        let answer = send_json(app, &s.cookies, "POST", &new, &sent).await;
        if answer.status.is_success() == required {
            told.push(format!(
                "new, required {required}, {see}: {}",
                answer.status
            ));
        }
    }
    told
}

/// A link somebody else stores while a save waits for the comment stays, unless the
/// save has a link of its own there: when its writer was shown none, and when they
/// cleared the one they saw, left it out or sent it as it was.
#[test]
fn a_save_keeps_the_link_another_stores_meanwhile() {
    run_test(async {
        let app = shared_app().await;
        let (hidden, none, open) = tokio::join!(
            saved_meanwhile(app, true, 0),
            saved_meanwhile(app, false, 0),
            saved_meanwhile(app, true, 1),
        );
        let lost = [hidden, none, open].concat();
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// Where a link stored while a save waited is lost, the comment holding one or not, to an
/// item of `status`.
async fn saved_meanwhile(app: &TestApp, holds: bool, status: i16) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    let raw = common::tool_token(app, s.who).await;
    let uri = format!("/api/v1/comment/{}", s.comment);
    let own = format!("/comment/{}/edit", s.comment);
    let moderate = format!("/admin/content/comments/{}/edit", s.comment);
    let newer = json!({ "uri": "https://example.com/", "title": "Newer" });
    let mine = json!({ "uri": "https://example.com/mine", "title": "Mine" });
    let body = json!({ "value": "said", "format": "plain_text" });
    let mut lost = Vec::new();
    let held = if holds {
        json!({ "see": s.link })
    } else {
        json!({})
    };
    s.publish(app, status).await;
    let mut sends = vec![None, Some(json!(null)), Some(mine.clone())];
    if status == 1 {
        sends.push(Some(s.link.clone()));
    }
    for door in ["the API", "the tool", "own", "moderation"] {
        for see in &sends {
            // A form always sends its field.
            if see.is_none() && ["own", "moderation"].contains(&door) {
                continue;
            }
            s.hold(app, held.clone()).await;
            let save = async {
                let mut fields = json!({ "note": "n" });
                if let Some(see) = see {
                    fields["see"] = see.clone();
                }
                match door {
                    "the API" => {
                        let change = json!({ "fields": fields });
                        let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                        answer.status
                    }
                    "the tool" => {
                        fields["body"] = body.clone();
                        let input = json!({ "id": s.comment, "fields": fields });
                        common::call_tool(app, &raw, "item_update", input).await.0
                    }
                    _ => {
                        let (at, form) = match door {
                            "own" => (&own, "comment_edit"),
                            _ => (&moderate, "comment_edit_form"),
                        };
                        let see = fields["see"].clone();
                        let address = match see["target_item"].as_str() {
                            Some(id) => format!("/item/{id}"),
                            None => see["uri"].as_str().unwrap_or_default().to_string(),
                        };
                        let pairs = [
                            ("body", "said"),
                            ("note", "n"),
                            ("see", &address),
                            ("see_title", see["title"].as_str().unwrap_or_default()),
                            ("status", "1"),
                        ];
                        submit(app, &s.cookies, at, form, at, &pairs).await.status
                    }
                }
            };
            let answer = s.meanwhile(app, json!({ "see": newer }), save).await;
            let now = s.fields(app).await;
            let expected = if see.as_ref() == Some(&mine) {
                &mine
            } else {
                &newer
            };
            if now["see"] != *expected || now["note"] != json!("n") {
                lost.push(format!("{door}, {status}, {held}, {see:?}: {answer} {now}"));
            }
        }
    }
    lost
}

/// The rules across fields say nothing of a link stored while the save waited, which
/// its writer may not be allowed to see.
#[test]
fn a_rule_says_nothing_of_a_link_stored_meanwhile() {
    run_test(async {
        let app = shared_app().await;
        let rules = json!([{ "required_when": {
            "field": "why", "when": { "field": "see", "not_empty": true } } }]);
        let s = Linked::new(app, rules, &[]).await;
        let raw = common::tool_token(app, s.who).await;
        let uri = format!("/api/v1/comment/{}", s.comment);
        let mut told = Vec::new();
        for door in ["the API", "the tool", "the form"] {
            // The save takes away what the rule asks for with a link.
            s.hold(app, json!({ "note": "a", "why": "b" })).await;
            let save = async {
                match door {
                    "the API" => {
                        let change = json!({ "fields": { "why": null } });
                        let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                        answer.status
                    }
                    "the tool" => {
                        let body = json!({ "value": "said", "format": "plain_text" });
                        let fields = json!({ "body": body, "note": "a" });
                        let input = json!({ "id": s.comment, "fields": fields });
                        common::call_tool(app, &raw, "item_update", input).await.0
                    }
                    _ => {
                        let at = format!("/comment/{}/edit", s.comment);
                        let pairs = [("body", "said"), ("note", "a"), ("why", "")];
                        submit(app, &s.cookies, &at, "comment_edit", &at, &pairs)
                            .await
                            .status
                    }
                }
            };
            let status = s.meanwhile(app, json!({ "see": s.link }), save).await;
            let now = s.fields(app).await;
            let saved = [StatusCode::OK, StatusCode::SEE_OTHER].contains(&status);
            if !saved || now["see"] != s.link || now["why"] == json!("b") {
                told.push(format!("{door}: {status} {now}"));
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// A link its writer saw when they opened the form, or read the comment, is still the
/// same link when they save it untouched after its item was hidden from them, never the
/// item's address, which everybody would be shown. Also when the form came back with an
/// error, and when they change the link's text alone. An address typed where the form
/// showed no link is a new one, whether a link is there or not.
#[test]
fn a_link_hidden_after_the_form_was_drawn_stays_a_link_to_the_item() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        let raw = common::tool_token(app, s.who).await;
        let uri = format!("/api/v1/comment/{}", s.comment);
        let own = format!("/comment/{}/edit", s.comment);
        let moderate = format!("/admin/content/comments/{}/edit", s.comment);
        let address = format!("/item/{}", s.shut);
        let long = "x".repeat(400);
        let mut lost = Vec::new();
        for (at, form) in [(&own, "comment_edit"), (&moderate, "comment_edit_form")] {
            let post = async |html: &str, title: &str, subject: &str| {
                let pairs = [
                    ("body", "again"),
                    ("subject", subject),
                    ("see", &address),
                    ("see_title", title),
                    ("status", "1"),
                ];
                let request = Request::post(at)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                    .body(Body::from(encoded(common::form_fields(html, form), &pairs)))
                    .unwrap();
                send(app, &s.cookies, request).await
            };
            for (title, refused) in [
                ("Merger with Acme", false),
                ("Merger with Acme", true),
                ("Another text", false),
            ] {
                s.publish(app, 1).await;
                s.hold(app, json!({ "see": s.link })).await;
                let mut html = page(app, &s.cookies, at).await;
                assert!(html.contains(&s.shut.to_string()), "{html}");
                s.publish(app, 0).await;
                if refused {
                    html = post(&html, title, &long).await.html;
                    assert!(common::form_in(&html, form).is_some(), "{html}");
                }
                let status = post(&html, title, "").await.status;
                let now = s.fields(app).await;
                let expected = json!({ "target_item": s.shut, "title": title });
                if status != StatusCode::SEE_OTHER || now["see"] != expected {
                    lost.push(format!(
                        "{form}, {title}, refused {refused}: {status} {now}"
                    ));
                }
            }
            // Typed, and shown nothing.
            let mut two = Vec::new();
            for held in [json!({ "see": s.link }), json!({})] {
                s.hold(app, held).await;
                let html = page(app, &s.cookies, at).await;
                let status = post(&html, "Merger with Acme", "").await.status;
                two.push((status, s.fields(app).await));
            }
            if two[0] != two[1] || two[0].1["see"]["uri"] != json!(address) {
                lost.push(format!("{form}, typed: {two:?}"));
            }
        }
        // A client sends back what it read.
        for door in ["the API", "the tool"] {
            s.publish(app, 1).await;
            s.hold(app, json!({ "see": s.link })).await;
            let mut fields = if door == "the API" {
                let answer = get(app, &s.cookies, &uri).await;
                let read: Value = serde_json::from_str(&answer.html).expect("a comment");
                json!({ "see": read["fields"]["see"] })
            } else {
                let input = json!({ "id": s.comment });
                let read = common::call_tool(app, &raw, "item_get", input).await.1;
                let read = read.get("output").unwrap_or(&read);
                json!({ "body": read["fields"]["body"], "see": read["fields"]["see"] })
            };
            assert_eq!(fields["see"], s.link, "{door}");
            s.publish(app, 0).await;
            fields["note"] = json!("n");
            let status = if door == "the API" {
                let change = json!({ "fields": fields });
                send_json(app, &s.cookies, "PUT", &uri, &change)
                    .await
                    .status
            } else {
                let input = json!({ "id": s.comment, "fields": fields });
                common::call_tool(app, &raw, "item_update", input).await.0
            };
            let now = s.fields(app).await;
            if status != StatusCode::OK || now["see"] != s.link || now["note"] != json!("n") {
                lost.push(format!("{door}: {status} {now}"));
            }
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// A text in a format its editor may not use is shown and not offered, on the form
/// drawn again with an error as on the first.
#[test]
fn a_locked_text_stays_on_a_form_drawn_again() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let mut s = Linked::new(app, json!([]), &more).await;
        let note = json!({ "field_name": "note", "field_type": "TextLong", "label": "Note",
                           "required": false, "cardinality": 1, "settings": {} });
        s.comments = comment_type(app, &[note]).await;
        let told = "This field is in a text format you may not use";
        let locked = json!({ "value": "Set in stone", "format": "full_html" });
        let long = "x".repeat(400);
        let pairs = [
            ("subject", long.as_str()),
            ("body", "said"),
            ("status", "1"),
        ];
        let mut lost = Vec::new();
        for (at, form) in [
            (format!("/comment/{}/edit", s.comment), "comment_edit"),
            (
                format!("/admin/content/comments/{}/edit", s.comment),
                "comment_edit_form",
            ),
        ] {
            s.hold(app, json!({ "note": locked })).await;
            let html = page(app, &s.cookies, &at).await;
            assert!(
                html.contains(told) && html.contains("Set in stone"),
                "{html}"
            );
            let again = submit(app, &s.cookies, &at, form, &at, &pairs).await.html;
            assert!(common::form_in(&again, form).is_some(), "{again}");
            if !again.contains(told) || !again.contains("Set in stone") {
                lost.push(form);
            }
        }
        assert!(lost.is_empty(), "{lost:?}");
    });
}

/// Which links were withheld from a form is known only from its saved state. When the
/// first read of it fails, the save changes no field, whatever a later read says, and
/// a form drawn again with an error offers none to fill in.
#[test]
fn a_form_whose_state_was_not_read_clears_no_link() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        let own = format!("/comment/{}/edit", s.comment);
        let moderate = format!("/admin/content/comments/{}/edit", s.comment);
        // A policy hides the state of one form from the first read of it, on the one
        // table every copy of this test has.
        common::hold_across_processes(&app.db, "comment_fields_test form state").await;
        let name = format!("p10_{}", Uuid::now_v7().simple());
        let run = async |sql: String| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .unwrap();
        };
        let (pool, made) = (app.db.clone(), name.clone());
        common::defer_cleanup(move || async move {
            let sql = format!(
                "ALTER TABLE form_state_cache NO FORCE ROW LEVEL SECURITY; \
                 ALTER TABLE form_state_cache DISABLE ROW LEVEL SECURITY; \
                 DROP POLICY IF EXISTS {made} ON form_state_cache; \
                 DROP POLICY IF EXISTS {made}_all ON form_state_cache; \
                 DROP SEQUENCE IF EXISTS {made}"
            );
            let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&pool).await;
        });
        run(format!(
            "CREATE SEQUENCE {name}; \
             CREATE POLICY {name}_all ON form_state_cache USING (true) WITH CHECK (true); \
             ALTER TABLE form_state_cache ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE form_state_cache FORCE ROW LEVEL SECURITY"
        ))
        .await;
        let hide_once = async |html: &str, form: &str| {
            let sent = common::form_fields(html, form);
            let id = sent
                .split('&')
                .find_map(|pair| pair.strip_prefix("_form_build_id="))
                .expect("a build id");
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
            );
            run(format!(
                "DROP POLICY IF EXISTS {name} ON form_state_cache; \
                 ALTER SEQUENCE {name} RESTART; \
                 CREATE POLICY {name} ON form_state_cache AS RESTRICTIVE FOR SELECT \
                 USING (CASE WHEN form_build_id = '{id}' THEN nextval('{name}') > 1 ELSE true END)"
            ))
            .await;
        };
        let post = async |uri: &str, form: &str, html: &str, pairs: &[(&str, &str)]| {
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                .body(Body::from(encoded(common::form_fields(html, form), pairs)))
                .unwrap();
            send(app, &s.cookies, request).await
        };
        // How often the hidden state was asked for: the first time it was not there.
        let reads = async || -> i64 {
            let sql = format!("SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM {name}");
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let pairs = [
            ("body", "again"),
            ("see", ""),
            ("see_title", ""),
            ("status", "1"),
        ];
        let long = "x".repeat(400);
        let mut wrong = pairs.to_vec();
        wrong.push(("subject", &long));
        let mut lost = Vec::new();
        for (uri, form) in [(&own, "comment_edit"), (&moderate, "comment_edit_form")] {
            for refused in [0, 2] {
                s.publish(app, 0).await;
                s.hold(app, json!({ "see": s.link })).await;
                let mut html = page(app, &s.cookies, uri).await;
                s.publish(app, 1).await;
                hide_once(&html, form).await;
                assert_eq!(reads().await, 0);
                for _ in 0..refused {
                    html = post(uri, form, &html, &wrong).await.html;
                    assert!(reads().await > 1, "{form}: hidden once, and read after");
                    assert!(common::form_in(&html, form).is_some(), "{html}");
                    let see = html.split("name=\"see\"").nth(1);
                    let see = see.and_then(|rest| rest.split('>').next());
                    if !see.is_some_and(|input| input.contains("disabled")) {
                        lost.push(format!("{form} does not show the field alone: {see:?}"));
                    }
                }
                let answer = post(uri, form, &html, &pairs).await;
                assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
                assert!(reads().await > 1, "{form}: hidden once, and read after");
                let now = s.fields(app).await;
                assert_eq!(now["body"]["value"], json!("again"));
                if now["see"] != s.link {
                    lost.push(format!("{form}, refused {refused}: {now}"));
                }
            }
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// A comment type is put back with the permissions of the fields it loses, or not at
/// all: when they cannot be taken away, the type and the grants stay as they were, and
/// the next try does both.
#[test]
fn a_type_is_put_back_together_with_its_field_permissions() {
    use trovato_kernel::content::field_limits::permission;
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[text("mood", "Mood")]).await;
        let types = app.state.content_types();
        types
            .add_field(&comments, "note", "Note", "text")
            .await
            .unwrap();
        let grant = permission("view", &comments, "note");
        let (who, _) = account(app, "bg11p10-both", &[&grant]).await;
        let (boss, _) = account(app, "bg11p10-boss", &["administer site"]).await;
        let raw = common::tool_token(app, boss).await;
        let stop = format!("p10_{}", Uuid::now_v7().simple());
        let (pool, name) = (app.db.clone(), stop.clone());
        common::defer_cleanup(move || async move {
            let sql = format!("DROP FUNCTION IF EXISTS {name}() CASCADE");
            let _ = sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&pool).await;
        });
        for sql in [
            format!(
                "CREATE FUNCTION {stop}() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'no revoke now'; END $$"
            ),
            format!(
                "CREATE TRIGGER {stop} BEFORE DELETE ON role_permissions FOR EACH ROW \
                 WHEN (OLD.permission = '{grant}') EXECUTE FUNCTION {stop}()"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .unwrap();
        }
        let restore = async || {
            let input = json!({ "content_type": comments });
            common::call_tool(app, &raw, "content_type_restore", input).await
        };
        // The type's own copy, the grant, and what the account may do.
        let state = async || {
            let (own, granted): (bool, bool) = sqlx::query_as(
                "SELECT EXISTS (SELECT 1 FROM site_item_type WHERE type = $1), \
                 EXISTS (SELECT 1 FROM role_permissions WHERE permission = $2)",
            )
            .bind(&comments)
            .bind(&grant)
            .fetch_one(&app.db)
            .await
            .unwrap();
            let user = app.state.users().find_by_id(who).await.unwrap().unwrap();
            let may = app
                .state
                .permissions()
                .user_permissions(&user)
                .await
                .unwrap();
            (own, granted, may.contains(&grant))
        };
        assert_eq!(state().await, (true, true, true));
        let (status, told) = restore().await;
        assert!(status.is_server_error(), "{status} {told}");
        assert_eq!(state().await, (true, true, true));

        let sql = format!("DROP FUNCTION {stop}() CASCADE");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&app.db)
            .await
            .unwrap();
        let (status, told) = restore().await;
        assert_eq!(status, StatusCode::OK, "{told}");
        assert_eq!(state().await, (false, false, false));
    });
}

/// Putting a comment type back that is refused takes no permission away.
#[test]
fn a_type_that_is_not_put_back_keeps_its_field_permissions() {
    use trovato_kernel::content::field_limits::permission;
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[text("mood", "Mood")]).await;
        let types = app.state.content_types();
        types.delete_field(&comments, "mood").await.unwrap();
        for (name, kind) in [("mood", "link"), ("note", "text")] {
            types.add_field(&comments, name, name, kind).await.unwrap();
        }
        types.delete_field(&comments, "mood").await.unwrap();
        let grant = permission("view", &comments, "note");
        let (who, _) = account(app, "bg11p10-grant", &[&grant]).await;
        let (boss, _) = account(app, "bg11p10-boss", &["administer site"]).await;
        let raw = common::tool_token(app, boss).await;
        let input = json!({ "content_type": comments });
        let (status, told) = common::call_tool(app, &raw, "content_type_restore", input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{told}");
        let kept: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM role_permissions p JOIN user_roles u USING (role_id) \
             WHERE u.user_id = $1 AND p.permission = $2)",
        )
        .bind(who)
        .bind(&grant)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(kept, "the refused restore took {grant}");
    });
}
