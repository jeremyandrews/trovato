#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every admin page, rendered in marker mode, has no interface text that did
//! not pass through the translation function.
//!
//! Marker mode (`TROVATO_I18N_MARKERS=1`, see `crate::i18n`) wraps each string
//! `t` returns in one pair of private use characters and each value a template
//! prints in another. Whatever letters are left outside both on a rendered
//! page reached it as a literal in a template, or as English built in Rust
//! and printed as trusted HTML: text no translation can reach. This test
//! starts at the Dashboard and the group landing pages, follows every admin
//! link it finds (one page per address shape: `/admin/content/{id}/edit` once,
//! not once per item), and reads every text node and every attribute a person
//! hears or sees (`aria-label`, `title`, `placeholder`, `alt`, a button's
//! `value`).
//!
//! Before B199 the admin had no translation function: every page fails.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;
mod site_log_rows;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app, test_ip_for};
use trovato_kernel::i18n;

/// Marker mode is read once per process, so it is set before the shared app
/// exists. This file is its own test binary: no other test sees it.
fn markers_on() {
    trovato_test_utils::env::set_env_default("TROVATO_I18N_MARKERS", "1");
    trovato_test_utils::env::set_env_default("TROVATO_PSEUDO_LOCALES", "1");
    assert!(
        i18n::markers_enabled(),
        "marker mode must be on before anything renders"
    );
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("accept", "text/html")
                .header("x-forwarded-for", test_ip_for("b199i18n"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// The kernel route patterns in docs/admin/inventory.md, as segment lists.
fn route_patterns() -> Vec<Vec<String>> {
    let doc = std::fs::read_to_string(common::project_root().join("docs/admin/inventory.md"))
        .expect("docs/admin/inventory.md");
    doc.lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.split('`').next())
        .filter(|p| p.starts_with("/admin"))
        .map(|p| p.split('/').map(str::to_string).collect())
        .collect()
}

/// The route a path is an instance of: `/admin/config/formats/full_html/edit`
/// is `/admin/config/formats/{format}/edit`, so each page type is read once.
/// A literal segment beats a parameter, so `/admin/content/add` is not
/// `/admin/content/{id}`. A path no kernel route matches (a plugin's page)
/// is its own type, with ids and numbers folded.
fn shape(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let mut best: Option<(usize, String)> = None;
    for pattern in route_patterns() {
        if pattern.len() != segments.len() {
            continue;
        }
        let mut literal = 0;
        let matches = pattern.iter().zip(&segments).all(|(p, s)| {
            if p.starts_with('{') {
                true
            } else {
                literal += 1;
                p == s
            }
        });
        if matches && best.as_ref().is_none_or(|(n, _)| literal > *n) {
            best = Some((literal, pattern.join("/")));
        }
    }
    if let Some((_, pattern)) = best {
        return pattern;
    }
    fold(path)
}

/// `/admin/x/0193…/edit` → `/admin/x/{id}/edit`.
fn fold(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let uuidish = seg.len() >= 32 && seg.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            let number = !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit());
            if uuidish || number { "{id}" } else { seg }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Pages that are not HTML pages, or that act when opened.
fn skip(path: &str) -> bool {
    path.ends_with("/screenshot")
        || path == "/admin/stage/current"
        || path.ends_with(".json")
        || path.contains("/export")
}

/// The same-site admin links on a page, markers removed, query and fragment
/// dropped.
fn admin_links(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in html.match_indices("href=\"") {
        let from = at + 6;
        let Some(len) = html[from..].find('"') else {
            continue;
        };
        let href = i18n::strip_markers(&html[from..from + len]).replace("&#x2F;", "/");
        let href = href.split(['?', '#']).next().unwrap_or("").to_string();
        if href == "/admin" || href.starts_with("/admin/") {
            out.push(href);
        }
    }
    out
}

/// Remove `<script>`, `<style>`, `<template>` and comments: their contents are
/// not text on the page. (Strings built in a page's script are the scripts'
/// own problem, out of this test's reach.)
fn drop_blocks(html: &str) -> String {
    let mut out = html.to_string();
    for (open, close) in [
        ("<script", "</script>"),
        ("<style", "</style>"),
        ("<!--", "-->"),
    ] {
        while let Some(start) = out.find(open) {
            let Some(len) = out[start..].find(close) else {
                break;
            };
            out.replace_range(start..start + len + close.len(), " ");
        }
    }
    out
}

/// HTML entities name letters (`&nbsp;`, `&middot;`) without being text.
fn drop_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match tail.find(';') {
            Some(end)
                if end <= 10
                    && tail[1..end]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '#') =>
            {
                out.push(' ');
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The value of `name="…"` in a tag's source.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let at = tag.find(&needle)? + needle.len();
    let len = tag[at..].find('"')?;
    Some(&tag[at..at + len])
}

/// Every piece of text on the page that reached it without `t` or a data
/// print: text nodes, and the attributes a person hears or sees.
fn untranslated(html: &str) -> Vec<String> {
    let body = drop_blocks(html);
    let mut found = Vec::new();
    let mut rest = body.as_str();
    while let Some(lt) = rest.find('<') {
        let text = &rest[..lt];
        if let Some(left) = i18n::untranslated_text(&drop_entities(text)) {
            found.push(left);
        }
        let Some(gt) = rest[lt..].find('>') else {
            break;
        };
        let tag = &rest[lt..lt + gt + 1];
        for name in [
            "aria-label",
            "title",
            "placeholder",
            "alt",
            "aria-description",
        ] {
            if let Some(v) = attr(tag, name)
                && let Some(left) = i18n::untranslated_text(&drop_entities(v))
            {
                found.push(format!("{name}=\"{left}\""));
            }
        }
        let button = tag.starts_with("<input")
            && matches!(attr(tag, "type"), Some("submit" | "button" | "reset"));
        if button
            && let Some(v) = attr(tag, "value")
            && let Some(left) = i18n::untranslated_text(&drop_entities(v))
        {
            found.push(format!("value=\"{left}\""));
        }
        rest = &rest[lt + gt + 1..];
    }
    found
}

/// The `<title>`, for the failure message.
fn title_of(html: &str) -> String {
    html.split("<title>")
        .nth(1)
        .and_then(|t| t.split("</title>").next())
        .map(i18n::strip_markers)
        .unwrap_or_default()
}

/// Delete the account `name` when the running test ends, whether it passed
/// or failed: a test run leaves nothing behind. Only that one account: a
/// second copy of the same test running at once (the flake gate runs two)
/// keeps its own. Their roles go with the role tracker, their preferences
/// and role assignments with the account.
fn forget_when_done(app: &TestApp, name: &str) {
    let db = app.db.clone();
    let name = name.to_string();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(name)
            .execute(&db)
            .await
            .expect("delete this test's user");
    });
}

/// A site log row as the AI switch writes one (`services::ai_switch`): its
/// context holds booleans, a number and a null (an emergency switch names no
/// feature) beside the strings, where the kernel's own rows hold strings only.
fn switch_shaped_row() -> site_log_rows::Row<'static> {
    site_log_rows::Row {
        level: "warn",
        log_type: "b602test",
        message: "AI switch changed",
        context: serde_json::json!({
            "level": "emergency",
            "feature": null,
            "off": true,
            "emergency_off": false,
            "changed_at": 1_765_000_000,
            "changed_by": "b602",
        }),
    }
}

#[test]
fn every_admin_page_passes_all_its_interface_text_through_the_translation_function() {
    markers_on();
    run_test(async {
        let app = shared_app().await;
        for plugin in [
            "trovato_comments",
            "trovato_categories",
            "trovato_content_translation",
            "trovato_media",
            "trovato_audit_log",
        ] {
            // The plugin's own tables first: on a fresh database nothing has
            // created them, and the audit log page reads `audit_log`.
            common::ensure_plugin_tables(app, plugin);
            app.ensure_plugin_enabled(plugin).await;
        }
        app.ensure_conference_items().await;
        let name = common::username("b199i18n");
        forget_when_done(app, &name);
        let cookies = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple",
                &format!("{name}@test.local"),
            )
            .await;

        // The site log lists whatever every target wrote; the crawl reads
        // the log filtered to a row of its own (B602), one written like an
        // AI switch audit row, its context booleans and a number.
        let log_marker = site_log_rows::marker("b602crawl");
        site_log_rows::own_rows(&app.db, &log_marker, &[switch_shaped_row()]).await;

        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back("/admin".to_string());
        // Before any link to the unfiltered log: the log page's shape is
        // read once, and this is the reading.
        queue.push_back(site_log_rows::page_for(&log_marker, ""));
        for slug in [
            "content",
            "structure",
            "appearance",
            "people",
            "extend",
            "config",
            "reports",
        ] {
            queue.push_back(format!("/admin/{slug}/overview"));
        }
        queue.push_back("/admin/preferences".to_string());
        queue.push_back("/admin/search?q=content".to_string());

        let mut seen_shapes = BTreeSet::new();
        let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut errors = Vec::new();
        let mut pages = 0;
        while let Some(path) = queue.pop_front() {
            let bare = path.split('?').next().unwrap_or("").to_string();
            if skip(&bare) || !seen_shapes.insert(shape(&bare)) {
                continue;
            }
            pages += 1;
            assert!(pages < 400, "the crawl ran away: {seen_shapes:?}");
            let (status, content_type, html) = get(app, &cookies, &path).await;
            if status.is_server_error() {
                errors.push(format!("{path}: {status}"));
                continue;
            }
            if status != StatusCode::OK || !content_type.starts_with("text/html") {
                continue;
            }
            for link in admin_links(&html) {
                queue.push_back(link);
            }
            let left = untranslated(&html);
            if !left.is_empty() {
                let mut left = left;
                left.dedup();
                failures.insert(format!("{} ({})", shape(&bare), title_of(&html)), left);
            }
        }

        assert!(
            errors.is_empty(),
            "admin pages answered with a server error:\n{}",
            errors.join("\n")
        );
        assert!(
            pages > 40,
            "the crawl reached only {pages} pages: {seen_shapes:?}"
        );
        let report: Vec<String> = failures
            .iter()
            .map(|(page, texts)| format!("{page}\n    {}", texts.join("\n    ")))
            .collect();
        assert!(
            failures.is_empty(),
            "{} of {pages} admin page types print text that never passed through t():\n{}",
            failures.len(),
            report.join("\n")
        );
    });
}

/// Every value in a site log row's context reaches the page as data, whatever
/// its JSON kind (B602). The AI switch writes booleans and a number there;
/// Tera escapes and marks only a string it prints, so before the template sent
/// the rest through `json_encode` an AI switch row printed `=false` outside
/// any marker, and a list in a context went out unescaped. The words people
/// read stay the same: `emergency_off=false`.
#[test]
fn the_site_log_prints_every_context_value_as_escaped_data() {
    markers_on();
    run_test(async {
        let app = shared_app().await;
        let marker = site_log_rows::marker("b602kinds");
        let mut row = switch_shaped_row();
        row.context["tags"] = serde_json::json!(["<em>b602</em>", 2]);
        row.context["nested"] = serde_json::json!({"on": true});
        site_log_rows::own_rows(&app.db, &marker, &[row]).await;
        let name = common::username("b602log");
        forget_when_done(app, &name);
        let cookies = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple",
                &format!("{name}@test.local"),
            )
            .await;
        let (status, _, html) = get(app, &cookies, &site_log_rows::page_for(&marker, "")).await;
        assert_eq!(status, StatusCode::OK);
        let shown = i18n::strip_markers(&html);
        assert!(
            shown.contains(&format!("AI switch changed {marker}")),
            "the row is listed: {shown}"
        );
        let left = untranslated(&html);
        assert!(
            left.is_empty(),
            "the site log prints text that never passed through t(): {left:?}"
        );
        assert!(
            !shown.contains("<em>b602"),
            "markup in a context list is escaped: {shown}"
        );
        assert!(shown.contains("&lt;em&gt;b602"), "and printed: {shown}");
        for pair in [
            "emergency_off=false",
            "off=true",
            "changed_at=1765000000",
            "changed_by=b602",
            "level=emergency",
            "nested={&quot;on&quot;:true}",
            // A null (an emergency switch names no feature) prints nothing.
            "feature=</span>",
        ] {
            assert!(shown.contains(pair), "{pair} is printed: {shown}");
        }
    });
}

/// The inline comment form's reply bar ("Replying to comment", its Cancel
/// button) is interface text built in Rust, translated before it goes in
/// (B602). The front-end crawl reaches an item with comments open only when
/// some other target has left one behind, which is how a database the suite
/// had filled once showed the bar's words untranslated; this item is the
/// test's own.
#[test]
fn the_comment_reply_bar_is_translated() {
    markers_on();
    run_test(async {
        let app = shared_app().await;
        common::ensure_plugin_tables(app, "trovato_comments");
        app.ensure_plugin_enabled("trovato_comments").await;
        let name = format!(
            "b602cmt{}",
            &uuid::Uuid::now_v7().simple().to_string()[20..]
        );
        let settings = serde_json::json!({ "fields": [] });
        let db = app.db.clone();
        let owned = name.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(owned)
                .execute(&db)
                .await
                .expect("remove this test's item type");
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, '', true, 'Title', 'b602_test', $2)",
        )
        .bind(&name)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(&name, &name, None, settings)
            .await
            .ok();
        let system = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let item = app
            .state
            .items()
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: name.clone(),
                    title: format!("Comment bar {name}"),
                    author_id: uuid::Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &system,
            )
            .await
            .expect("create this test's item")
            .id;
        let items = app.state.clone();
        common::defer_cleanup(move || async move {
            items.items().delete(item, &system).await.ok();
        });
        let admin = common::username("b602cmt");
        forget_when_done(app, &admin);
        let cookies = app
            .create_and_login_admin(
                &admin,
                "correct-horse-battery-staple",
                &format!("{admin}@test.local"),
            )
            .await;
        let (status, _, html) = get(app, &cookies, &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(r#"id="replying-to""#),
            "the inline comment form and its reply bar: {html}"
        );
        assert_eq!(untranslated(&without_snippets(&html)), Vec::<String>::new());
    });
}

/// The same-site front-end page links on a page: not the admin, not files,
/// feeds, scripts or the API, and not a link that acts when followed.
fn front_end_links(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in html.match_indices("href=\"") {
        let from = at + 6;
        let Some(len) = html[from..].find('"') else {
            continue;
        };
        let href = i18n::strip_markers(&html[from..from + len]).replace("&#x2F;", "/");
        let href = href.split('#').next().unwrap_or("").to_string();
        let bare = href.split('?').next().unwrap_or("");
        let page = bare.starts_with('/')
            && !bare.starts_with("//")
            && !bare.starts_with("/admin")
            && !bare.starts_with("/static")
            && !bare.starts_with("/api")
            && !bare.starts_with("/files")
            && !bare.starts_with("/system")
            && !bare.contains("logout")
            && !bare.contains("data-export")
            && !bare.contains("/unsubscribe")
            && !bare.ends_with(".xml")
            && !bare.ends_with(".json")
            && !bare.ends_with("/feed")
            && !bare.ends_with("/rss")
            && !bare.ends_with("/atom");
        // A link longer than any server takes (a page address a link carries
        // into the next page grows with each hop) ends the crawl at it: the
        // request could not even be built.
        if page && href.len() <= 2048 {
            out.push(href);
        }
    }
    out
}

/// A search result's snippet is the item's own text, printed as built HTML
/// (`| safe`, its `<mark>`s in it), so no data marker can wrap it: the
/// site's content, not interface text, and left out of the check.
fn without_snippets(html: &str) -> String {
    let open = "<p class=\"lens__excerpt\">";
    let mut out = html.to_string();
    let mut from = 0;
    while let Some(at) = out[from..].find(open).map(|a| a + from) {
        let body = at + open.len();
        let Some(len) = out[body..].find("</p>") else {
            break;
        };
        out.replace_range(body..body + len, "");
        from = body;
    }
    out
}

/// Every front-end page a visitor or a signed-in person reaches, rendered in
/// marker mode, prints no interface text that skipped `t` (B86b): the
/// templates' words, the words a handler writes in Rust (a page title, the
/// error page's heading), and the words a form builder writes, which the
/// front-end form templates now translate as the admin's do. The crawl starts
/// at the pages nobody links to from the front page and follows front-end
/// links, one page per address shape, anonymous and then signed in.
#[test]
fn every_front_end_page_passes_all_its_interface_text_through_the_translation_function() {
    markers_on();
    run_test(async {
        let app = shared_app().await;
        for plugin in ["trovato_comments", "trovato_categories"] {
            common::ensure_plugin_tables(app, plugin);
            app.ensure_plugin_enabled(plugin).await;
        }
        app.ensure_conference_items().await;
        let name = common::username("b86bfront");
        forget_when_done(app, &name);
        let signed_in = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple",
                &format!("{name}@test.local"),
            )
            .await;

        let starts = [
            "/",
            "/user/login",
            "/user/register",
            "/user/password",
            "/search",
            "/search?q=conference",
            "/search?q=a",
            "/b86b-no-such-page",
            "/it/b86b-no-such-page",
            "/admin",
        ];
        let signed_in_starts = [
            "/",
            "/user/profile",
            "/user/sessions",
            "/user/tokens",
            "/user/passkeys",
            "/user/delete",
        ];

        let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut errors = Vec::new();
        let mut pages = 0;
        for (who, cookies, start) in [
            ("anonymous", "", &starts[..]),
            ("signed in", signed_in.as_str(), &signed_in_starts[..]),
        ] {
            let mut seen_shapes = BTreeSet::new();
            let mut queue: VecDeque<String> = start.iter().map(|s| s.to_string()).collect();
            while let Some(path) = queue.pop_front() {
                let shape_of = fold(&path);
                if !seen_shapes.insert(shape_of.clone()) {
                    continue;
                }
                pages += 1;
                assert!(pages < 300, "the crawl ran away: {seen_shapes:?}");
                let (status, content_type, html) = get(app, cookies, &path).await;
                if status.is_server_error() {
                    errors.push(format!("{who} {path}: {status}"));
                    continue;
                }
                if !content_type.starts_with("text/html") {
                    continue;
                }
                for link in front_end_links(&html) {
                    queue.push_back(link);
                }
                let mut left = untranslated(&without_snippets(&html));
                if !left.is_empty() {
                    left.dedup();
                    failures.insert(format!("{who} {shape_of} ({})", title_of(&html)), left);
                }
            }
        }

        assert!(
            errors.is_empty(),
            "front-end pages answered with a server error:\n{}",
            errors.join("\n")
        );
        assert!(pages > 15, "the crawl reached only {pages} pages");
        let report: Vec<String> = failures
            .iter()
            .map(|(page, texts)| format!("{page}\n    {}", texts.join("\n    ")))
            .collect();
        assert!(
            failures.is_empty(),
            "{} of {pages} front-end page types print text that never passed through t():\n{}",
            failures.len(),
            report.join("\n")
        );
    });
}

/// A word a form builder writes in Rust (a field's title, a button) is seen
/// too: in marker mode the engine marks it, `t` drops the mark, and one
/// printed without `t` is reported. The admin form templates and the front
/// end's translate every such word.
#[test]
fn form_builder_words_are_translated_on_admin_forms_and_caught_where_not() {
    markers_on();
    use trovato_kernel::form::{Form, FormElement};
    let engine = trovato_kernel::theme::ThemeEngine::new(
        &[common::project_root().join("templates")],
        None,
        std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
    )
    .unwrap();
    let form = |action: &str| {
        Form::new("b199_marker")
            .action(action)
            .element(
                "name",
                FormElement::textfield()
                    .title("Name")
                    .description("What people call it.")
                    .required(),
            )
            .element(
                "size",
                FormElement::radio(vec![("s".into(), "Small".into())]).title("Size"),
            )
            .element("save", FormElement::submit("Save"))
    };
    let admin = i18n::scope("en", || engine.render_form(&form("/admin/b199")).unwrap());
    assert_eq!(untranslated(&admin), Vec::<String>::new(), "{admin}");

    // A field that takes several values is a container titled with the
    // field's own label: the site's data, printed as it is, not a word
    // written in Rust.
    let multi = Form::new("b199_multi").action("/admin/b199").element(
        "field_tags",
        FormElement::container()
            .title("Tags")
            .child("field_tags[0]", FormElement::textfield()),
    );
    let admin = i18n::scope("en", || engine.render_form(&multi).unwrap());
    assert_eq!(untranslated(&admin), Vec::<String>::new(), "{admin}");

    // The front end's form templates translate the same words (B86b).
    let front = i18n::scope("en", || engine.render_form(&form("/b199")).unwrap());
    assert_eq!(untranslated(&front), Vec::<String>::new(), "{front}");

    // And a word printed without `t` is still caught: the mark survives a
    // plain print (`i18n::tests::a_form_builder_word_is_reported_unless_it_went_through_t`
    // proves the same on the function itself).
    let printed = format!("<p>{}</p>", i18n::marker_escape(&i18n::mark_built("Save")));
    assert_eq!(untranslated(&printed), vec!["Save".to_string()]);
}

/// A select whose labels are the site's data (category, tag, stage or field
/// names) prints them as data, not through the translation function, which
/// would show a catalog's word in place of a label that happens to match an
/// English source string. Other selects still translate their labels.
#[test]
fn data_option_labels_are_printed_as_data_not_translated() {
    markers_on();
    use trovato_kernel::form::{Form, FormElement};
    let engine = trovato_kernel::theme::ThemeEngine::new(
        &[common::project_root().join("templates")],
        None,
        std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
    )
    .unwrap();
    let form = Form::new("data_options")
        .action("/admin/data-options")
        .element(
            "category",
            FormElement::select(vec![("c1".into(), "Page".into())])
                .data_options()
                .title("Category"),
        )
        .element(
            "status",
            FormElement::select(vec![("1".into(), "Published".into())]).title("Status"),
        );
    let html = i18n::scope("en", || engine.render_form(&form).unwrap());
    let (t_open, t_close) = (i18n::MARK_T_OPEN, i18n::MARK_T_CLOSE);
    assert!(
        !html.contains(&format!("{t_open}Page{t_close}")),
        "a data label is not translated: {html}"
    );
    assert!(
        html.contains(&format!("{t_open}Published{t_close}")),
        "a Rust label still is: {html}"
    );
    assert_eq!(untranslated(&html), Vec::<String>::new(), "{html}");
}

/// The form for a moderated type says its current state through the
/// translation function too, not as English written in Rust.
#[test]
fn the_moderation_state_on_an_item_form_is_translated() {
    markers_on();
    run_test(async {
        let app = shared_app().await;
        let name = format!(
            "b199mod{}",
            &uuid::Uuid::now_v7().simple().to_string()[20..]
        );
        let settings = serde_json::json!({ "fields": [], "moderation": true });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, '', true, 'Title', 'b199_test', $2)",
        )
        .bind(&name)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(&name, &name, None, settings)
            .await
            .ok();
        let admin = common::username("b199i18nmod");
        forget_when_done(app, &admin);
        let cookies = app
            .create_and_login_admin(
                &admin,
                "correct-horse-battery-staple",
                &format!("{admin}@test.local"),
            )
            .await;
        let (status, _, html) = get(app, &cookies, &format!("/admin/content/add/{name}")).await;
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&name)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("moderation-current"), "{html}");
        assert_eq!(untranslated(&html), Vec::<String>::new());
    });
}

/// A message the people screens build with a value in it ("Username '{name}'
/// is already taken.") is translated before the value goes in, since a
/// catalog holds the sentence with its placeholder, never with one particular
/// name. In marker mode that shows on the page as the name printed as data
/// inside the translated sentence, where a sentence filled in first would be
/// one translated string with the name inside it.
#[test]
fn a_taken_username_is_refused_in_words_translated_before_the_name_goes_in() {
    markers_on();
    run_test(async {
        let app = shared_app().await;
        let admin = common::username("b199i18ntaken");
        forget_when_done(app, &admin);
        let cookies = app
            .create_and_login_admin(
                &admin,
                "correct-horse-battery-staple",
                &format!("{admin}@test.local"),
            )
            .await;
        let (status, _, html) = get(app, &cookies, "/admin/people/add").await;
        assert_eq!(status, StatusCode::OK);
        let fields = common::form_fields(&i18n::strip_markers(&html), "user_form");
        let response = app
            .request_with_cookies(
                Request::post("/admin/people/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", test_ip_for("b199i18n"))
                    .body(Body::from(format!(
                        "{fields}&name={admin}&mail={}&password=correct-horse-battery-staple",
                        urlencoding::encode(&format!("other-{admin}@test.local"))
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes).into_owned();
        assert_eq!(status, StatusCode::OK, "the form again: {html}");
        let name_as_data = format!("{}{admin}{}", i18n::MARK_DATA_OPEN, i18n::MARK_DATA_CLOSE);
        let refusal = html
            .split(i18n::MARK_T_OPEN)
            .find(|part| part.contains("is already taken."))
            .unwrap_or_else(|| panic!("the refusal is on the page: {html}"));
        assert!(
            refusal.contains(&name_as_data),
            "the name goes into the translated sentence as data: {refusal:?}"
        );
    });
}
