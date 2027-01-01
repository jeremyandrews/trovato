//! What the tests of the fields of comments make, send and read. Included with `#[path]` by
//! `comment_fields_test`, `comment_fields_access_test` and `comment_field_links_test`.

#![allow(dead_code)]

use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::item_type::{CreateItemType, ItemType};
use trovato_kernel::tap::UserContext;
use trovato_kernel_test_common::{self as common, TestApp, defer_cleanup};
use uuid::Uuid;

// =============================================================================
// What a test makes
// =============================================================================

pub fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

pub fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Remove the type `name`, its items and the comments on them when the test
/// ends, whichever type those comments are of.
pub fn forget_type(app: &TestApp, name: &str) {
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
pub fn rating(required: bool) -> Value {
    json!({ "field_name": "rating", "field_type": "Integer", "label": "Rating",
            "required": required, "cardinality": 1,
            "settings": { "constraints": { "min": 1, "max": 5 } } })
}

/// A line of text named `name`.
pub fn text(name: &str, label: &str) -> Value {
    json!({ "field_name": name, "field_type": { "Text": { "max_length": null } }, "label": label,
            "required": false, "cardinality": 1, "settings": {} })
}

/// What every comment type is made of, with `extra` fields after it.
pub fn comment_settings(extra: &[Value]) -> Value {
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
pub async fn comment_type(app: &TestApp, extra: &[Value]) -> String {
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
pub async fn host_type(app: &TestApp, comments: Option<&str>) -> String {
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
pub async fn host_of(app: &TestApp, item_type: &str, title: &str) -> Uuid {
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
pub const COMMENTER: &[&str] = &[
    "access content",
    "post comments",
    "skip comment approval",
    "edit own comments",
];

/// A signed in account holding `permissions`, deleted when the test ends.
pub async fn account(app: &TestApp, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
    common::user_holding(app, prefix, permissions).await
}

/// An administrator's cookies.
pub async fn administrator(app: &TestApp) -> String {
    common::owned_login(app, "bg11p10-admin", true).await.1
}

// =============================================================================
// Requests
// =============================================================================

pub struct Answer {
    pub status: StatusCode,
    pub location: String,
    pub html: String,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.html).unwrap_or_else(|e| panic!("{e}: {}", self.html))
    }
}

pub async fn send(app: &TestApp, cookies: &str, request: Request<Body>) -> Answer {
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

pub async fn get(app: &TestApp, cookies: &str, uri: &str) -> Answer {
    let request = Request::get(uri)
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::empty())
        .unwrap();
    send(app, cookies, request).await
}

/// The page at `uri`, which must open.
pub async fn page(app: &TestApp, cookies: &str, uri: &str) -> String {
    let answer = get(app, cookies, uri).await;
    assert_eq!(answer.status, StatusCode::OK, "GET {uri}: {}", answer.html);
    answer.html
}

pub fn encoded(start: String, pairs: &[(&str, &str)]) -> String {
    pairs.iter().fold(start, |body, (name, value)| {
        format!(
            "{body}&{}={}",
            urlencoding::encode(name),
            urlencoding::encode(value)
        )
    })
}

/// Open `uri`, and post its form `form_id` to `to` with `pairs`.
pub async fn submit(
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
pub async fn say(app: &TestApp, cookies: &str, host: Uuid, pairs: &[(&str, &str)]) -> Answer {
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
pub async fn answer_to(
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
pub async fn send_json(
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
pub async fn stored(app: &TestApp, host: Uuid) -> Vec<(Uuid, String, Value)> {
    sqlx::query_as("SELECT id, type, fields FROM item WHERE host_id = $1 AND kind = 1 ORDER BY id")
        .bind(host)
        .fetch_all(&app.db)
        .await
        .expect("read the comments")
}

/// `html` with what differs from one run to the next written as a word: ids,
/// tokens, asset versions, times and the names a test makes up.
pub fn settled(html: &str, names: &[(&str, &str)]) -> String {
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
pub static SETTLED: LazyLock<Vec<(regex::Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r#"name="_token" value="[^"]*""#,
            r#"name="_token" value="TOKEN""#,
        ),
        (
            r#"name="_form_build_id" value="[^"]*""#,
            r#"name="_form_build_id" value="BUILD""#,
        ),
        (
            r#"name="csrf-token" content="[^"]*""#,
            r#"name="csrf-token" content="TOKEN""#,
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

// =============================================================================
// Write, check and show
// =============================================================================

/// The words of `html`, without its tags.
pub fn words(html: &str) -> String {
    let text = regex::Regex::new(r"(?s)<[^>]*>")
        .unwrap()
        .replace_all(html, " ")
        .into_owned();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `html` shows `value` right after the label `label`.
pub fn shows(html: &str, label: &str, value: &str) -> bool {
    // The stock look puts a colon after the label.
    let words = words(html);
    words.contains(&format!("{label} {value}")) || words.contains(&format!("{label}: {value}"))
}

/// Whether `form` marks the control `name` invalid and ties its message to it.
pub fn refused_beside(form: &str, name: &str) -> bool {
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

// =============================================================================
// Who may see and write a field
// =============================================================================

/// The secret a test looks for: no page or answer of a viewer without the
/// permission may hold it.
pub struct Secret {
    pub comments: String,
    pub host_name: String,
    pub host: Uuid,
    /// The comment holding [`Secret::word`].
    pub comment: Uuid,
    /// The comment holding another word, posted later.
    pub other: Uuid,
    pub word: String,
    /// An account that may see the field, and one that may not.
    pub reader: (Uuid, String),
    pub outsider: (Uuid, String),
}

/// Two comments with a line of text only a role may see and write, on an item
/// everybody reads.
pub async fn secret(app: &TestApp) -> Secret {
    secret_in(app, "mood").await
}

/// [`secret`], in the field `field`.
pub async fn secret_in(app: &TestApp, field: &str) -> Secret {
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

/// Register `definition` as a gather, removed with the test; its id.
pub async fn gather(app: &'static TestApp, definition: Value) -> String {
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

/// The values the controls of `form` hold for `name`: its slots in their order,
/// or the boxes ticked.
pub fn typed(form: &str, name: &str) -> Vec<String> {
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

/// The profile of `account`, made now for one the tests' own statement added.
pub async fn profile_of(app: &TestApp, account: Uuid) -> Uuid {
    sqlx::query("SELECT create_profiles(ARRAY[$1])")
        .bind(account)
        .execute(&app.db)
        .await
        .expect("make the profile");
    sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
        .bind(account)
        .fetch_one(&app.db)
        .await
        .expect("the account's profile")
}

/// Every address of an item that shows something, for comment `id` and two of its
/// versions: its own pages, the content screens' and its translations'.
pub fn item_pages(id: Uuid, [older, newer]: [Uuid; 2]) -> Vec<String> {
    let (item, admin) = (format!("/item/{id}"), format!("/admin/content/{id}"));
    let translated = format!("{admin}/translate/fr");
    vec![
        item.clone(),
        format!("{item}/edit"),
        format!("{item}/delete"),
        format!("{item}/latest"),
        format!("{item}/revisions"),
        format!("{item}/revisions/{older}"),
        format!("{item}/revisions/{older}/delete"),
        format!("{item}/revisions/compare?from={older}&to={newer}"),
        format!("{admin}/edit"),
        format!("{admin}/delete"),
        format!("{admin}/clone"),
        format!("{admin}/translate"),
        translated.clone(),
        format!("{translated}/delete"),
        format!("{translated}/delete-for-good"),
        format!("{translated}/revisions"),
        format!("{translated}/revisions/{older}"),
        format!("{translated}/revisions/compare?from={older}&to={newer}"),
        format!("/api/v1/item/{id}"),
        format!("/api/v1/item/{id}/comments"),
        format!("/api/v1/item/{id}/translations"),
        format!("/api/v1/item/{id}/translations/fr"),
    ]
}

/// The versions of `item`, the oldest first.
pub async fn versions(app: &TestApp, item: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM item_revision WHERE item_id = $1 ORDER BY created, id")
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// What opens every screen of an item to a comment, beside the comment's fields.
pub const EVERY_COMMENT: &[&str] = &[
    "administer comments",
    "access administration",
    "access administration pages",
    "administer content",
    "edit any content",
    "delete any content",
    "publish content",
    "translate content",
    "view revisions",
    "delete revisions",
];
