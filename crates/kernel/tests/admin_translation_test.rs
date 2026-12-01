#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The content translation admin pages, and the templates the kernel renders.
//!
//! `routes/admin_translation.rs` registers `/admin/content/{id}/translate` and
//! `/admin/content/{id}/translate/{lang}`, and `trovato_content_translation`
//! puts both in the admin menu. Each route renders a template that was never
//! written (`admin/content-translate-list.html`, `admin/content-translate-edit.html`),
//! so every request answered 500 with a Tera "template not found" error.
//!
//! Two layers of test. The pages themselves must render what the routes load.
//! And, because nothing checks at build time that a template name in Rust
//! source names a real file, a scan requires every template the kernel passes
//! to `render_admin_template` or `tera().render` to exist under `templates/`.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, project_root, run_test, shared_app};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", "10.73.0.1")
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

async fn create_item(app: &TestApp, title: &str) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("admin translation test".to_string()),
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .expect("create item")
        .id
}

/// An admin session with the translation plugin enabled and an item that has an
/// Italian translation and no Hebrew one.
async fn fixture(app: &TestApp) -> (String, Uuid, String) {
    common::ensure_translation_table(app);
    app.ensure_plugin_enabled("trovato_content_translation")
        .await;

    let tag = Uuid::now_v7().simple().to_string();
    let original = format!("Original {tag}");
    let item = create_item(app, &original).await;
    sqlx::query(
        "INSERT INTO item_translation (item_id, language, title, fields) \
         VALUES ($1, 'it', $2, '{\"field_note\": \"tradotto\"}'::jsonb)",
    )
    .bind(item)
    .bind(format!("Tradotto {tag}"))
    .execute(&app.db)
    .await
    .expect("record translation");

    let name = format!("transadmin_{tag}");
    let cookies = app
        .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    (cookies, item, tag)
}

#[test]
fn the_translation_list_renders_each_language_and_its_state() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, item, tag) = fixture(app).await;

        let (status, html) = get(app, &cookies, &format!("/admin/content/{item}/translate")).await;
        assert_eq!(status, StatusCode::OK, "translation list: {html}");

        assert!(html.contains(&format!("Original {tag}")));
        assert!(html.contains(&format!("Tradotto {tag}")));
        assert!(
            html.contains(&format!("/admin/content/{item}/translate/it")),
            "the Italian translation links to its page"
        );
        assert!(
            html.contains("Not translated"),
            "a language without a translation is shown as such"
        );
        // The list links into the write path now that there is one: a language
        // with a translation offers to edit it, one without offers to add it.
        assert!(
            html.contains(&format!("/admin/content/{item}/translate/it")),
            "an existing translation links to its edit screen"
        );
        // Since B199 the link names what it adds (WCAG 2.4.4), as one
        // translatable sentence.
        assert!(
            html.contains(">Add the Hebrew translation<"),
            "an untranslated language offers to add"
        );
    });
}

#[test]
fn the_translation_page_renders_an_existing_and_a_missing_translation() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, item, tag) = fixture(app).await;

        let (status, html) = get(
            app,
            &cookies,
            &format!("/admin/content/{item}/translate/it"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "existing translation: {html}");
        assert!(html.contains(&format!("Original {tag}")));
        // The stored title comes back as the value of the form's title input,
        // which is what makes it editable rather than merely displayed.
        assert!(html.contains(&format!("Tradotto {tag}")));
        assert!(
            html.contains("<form"),
            "the page carries the form that writes the translation"
        );
        assert!(
            html.contains(r#"name="_token""#),
            "and the form carries the same CSRF field the rest of the admin uses"
        );
        assert!(
            html.contains(r#"name="body""#),
            "the content type's own translatable field is on the form, got: {html}"
        );

        let (status, html) = get(
            app,
            &cookies,
            &format!("/admin/content/{item}/translate/he"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "missing translation: {html}");
        // The language code is a placeholder in one translatable sentence
        // since B199, no longer set in <code> mid-sentence.
        assert!(html.contains("This item has no he translation yet."));
    });
}

/// B157b (K-admin-content-list): the translation list names each language
/// (Italian, not it), as the language admin does.
#[test]
fn the_translation_list_names_the_languages() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, item, _) = fixture(app).await;
        let (_, html) = get(app, &cookies, &format!("/admin/content/{item}/translate")).await;
        assert!(html.contains("Italian <code>it</code>"), "{html}");
        assert!(html.contains(">Edit the Italian translation<"));
    });
}

/// B157b (K-admin-content-list): the content list has a row per translation,
/// a language column and filter, and its title filter finds a translation's
/// title, as Drupal's content overview does.
#[test]
fn the_content_list_lists_each_translation_and_filters_by_language() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, item, tag) = fixture(app).await;
        let translated = format!("Tradotto {tag}");

        let (status, html) = get(app, &cookies, &format!("/admin/content?q={tag}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&format!("Original {tag}")), "the item's row");
        assert!(
            html.contains(&translated),
            "the translation's own row, found by its title too"
        );
        assert!(
            html.contains(&format!("/admin/content/{item}/translate/it")),
            "the translation row links to its translation"
        );
        assert!(html.contains(r#"name="language""#), "the language filter");
        // Its Edit shows the verb and is named by the translation's title,
        // as every row action is.
        assert!(
            html.contains(&format!(
                r#"<a id="row-{item}.it" href="/admin/content/{item}/translate/it">{translated}</a>"#
            )),
            "the translation row's name element: {html}"
        );
        assert!(
            html.contains(&format!(
                r#"<a id="act-edit-{item}.it" aria-labelledby="act-edit-{item}.it row-{item}.it" href="/admin/content/{item}/translate/it">Edit</a>"#
            )),
            "the translation row's Edit: {html}"
        );

        // Filtered to Italian: the translation's row, not the English item's.
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content?q={tag}&language=it"),
        )
        .await;
        assert!(html.contains(&translated));
        assert!(
            !html.contains(&format!(r#"value="{item}""#)),
            "the English row (its bulk checkbox) is not listed under Italian"
        );

        // Filtered to Hebrew: nothing, the item has no Hebrew translation.
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content?q={tag}&language=he"),
        )
        .await;
        assert!(!html.contains(&translated));
        assert!(!html.contains(&format!("Original {tag}")));
    });
}

/// The first string literal after each occurrence of `call` in `source`.
fn template_names_after(source: &str, call: &str) -> Vec<String> {
    source
        .match_indices(call)
        .filter_map(|(at, _)| {
            let rest = &source[at + call.len()..];
            // Only the argument list of this call: stop at its own closing
            // paren, past any nested call such as the viewer argument of
            // `render_admin_template`, so a variable template name does not
            // borrow a later literal.
            let mut depth = 0usize;
            let end = rest
                .char_indices()
                .find(|&(_, c)| match c {
                    '(' => {
                        depth += 1;
                        false
                    }
                    ')' if depth == 0 => true,
                    ')' => {
                        depth -= 1;
                        false
                    }
                    _ => false,
                })
                .map_or(rest.len(), |(i, _)| i);
            let args = &rest[..end];
            let open = args.find('"')?;
            let name = args[open + 1..].split('"').next()?;
            name.ends_with(".html").then(|| name.to_string())
        })
        .collect()
}

fn rust_sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read source dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Every template name the kernel hands to the renderer names a real file.
#[test]
fn every_template_the_kernel_renders_exists() {
    let root = project_root();
    let mut files = Vec::new();
    rust_sources(&root.join("crates/kernel/src"), &mut files);

    let mut checked = 0;
    let mut missing = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).expect("read source");
        // Unit-test modules render synthetic templates they write themselves.
        let source = source
            .split("#[cfg(test)]")
            .next()
            .unwrap_or_default()
            .to_string();
        let names = template_names_after(&source, "render_admin_template(")
            .into_iter()
            .chain(template_names_after(&source, "tera().render("));
        for name in names {
            checked += 1;
            if !root.join("templates").join(&name).is_file() {
                missing.push(format!("{} renders {name}", file.display()));
            }
        }
    }

    assert!(
        checked >= 50,
        "found only {checked} template renders, so the scan is not seeing the source"
    );
    assert!(
        missing.is_empty(),
        "templates rendered by the kernel that do not exist:\n{}",
        missing.join("\n")
    );
}

// =============================================================================
// Problem 8 — the translation screens asked for `translate content` and nothing
// else.
//
// Both GET pages put the item, with every field, into the template context, and
// neither asked the access seam whether this translator may see the item at all.
// A translator could read the title, the log and every field of any draft on the
// site by guessing its id. The pages now require `view` on the item and load it
// through the field-filtering seam.
// =============================================================================

/// An unpublished item, which a translator with no view permission may not see.
async fn create_draft(app: &TestApp, title: &str) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(0),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("admin translation access test".to_string()),
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .expect("create draft")
        .id
}

#[test]
fn the_translation_pages_require_view_on_the_item() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;

        let tag = Uuid::now_v7().simple().to_string();
        let draft = create_draft(app, &format!("Translator Draft {tag}")).await;
        let published = create_item(app, &format!("Translator Public {tag}")).await;

        // A translator and nothing more.
        let (_, cookies) = common::user_holding(app, "transaccess", &["translate content"]).await;

        for path in [
            format!("/admin/content/{draft}/translate"),
            format!("/admin/content/{draft}/translate/it"),
        ] {
            let (status, html) = get(app, &cookies, &path).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{path} must answer as for a missing item"
            );
            assert!(
                !html.contains(&format!("Translator Draft {tag}")),
                "the draft's title must not reach the page, got {html}"
            );
        }

        // The same translator still works on an item they may see.
        for path in [
            format!("/admin/content/{published}/translate"),
            format!("/admin/content/{published}/translate/it"),
        ] {
            let (status, html) = get(app, &cookies, &path).await;
            assert_eq!(status, StatusCode::OK, "{path} must still render: {html}");
            assert!(
                html.contains(&format!("Translator Public {tag}")),
                "the page must still name the item, got {html}"
            );
        }
    });
}
