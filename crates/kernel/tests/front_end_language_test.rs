#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A front-end page translates its interface text into the request's active
//! language (B86b).
//!
//! The admin renders inside the admin shell's language scope; before B86b
//! nothing set one for a front-end render, so `t` there translated into
//! English whatever the `/it/...` prefix said, and the text a handler built
//! in Rust (the error page's heading) was never looked up at all. Every
//! request now records its negotiated language for its renders
//! (`crate::i18n::scope_request`), and a string with no translation in it
//! falls back to the site's default language, then the source.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};

const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

async fn page(app: &TestApp, path: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header(header::ACCEPT, BROWSER)
        .header("x-forwarded-for", common::test_ip_for("b86b-language"))
        .body(Body::empty())
        .unwrap();
    let response = app.request(request).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// An Italian `.po` file, as a translator would send it.
const ITALIAN_PO: &str = r#"
msgid ""
msgstr ""
"Language: it\n"

msgid "Page not found"
msgstr "Pagina non trovata"

#, fuzzy
msgid "Search this site"
msgstr "Cerca nel sito (da rivedere)"
"#;

/// The default language's own wording of one source string: what an Italian
/// page shows for a string Italian has no translation of.
const ENGLISH_PO: &str = r#"
msgid "Go to the home page"
msgstr "Back to the front page"
"#;

#[test]
fn a_front_end_page_is_translated_into_its_prefix_language_and_falls_back() {
    run_test(async {
        // An app built with the locale plugin on: its locale service exists
        // only on a state built with it enabled.
        let shared = shared_app().await;
        common::ensure_plugin_tables(shared, "trovato_locale");
        shared.ensure_plugin_enabled("trovato_locale").await;
        let app = &TestApp::new().await;
        let locale = app
            .state
            .locale()
            .expect("trovato_locale is enabled, so the app has a locale service")
            .clone();
        assert_eq!(locale.default_language(), app.state.default_language());

        let italian = trovato_kernel::i18n::po::parse(ITALIAN_PO).unwrap();
        assert_eq!(
            italian.len(),
            1,
            "the fuzzy entry and the header are skipped"
        );
        let english = trovato_kernel::i18n::po::parse(ENGLISH_PO).unwrap();
        locale.import_translations("it", &italian).await.unwrap();
        locale.import_translations("en", &english).await.unwrap();

        let missing = format!("/b86b-missing-{}", uuid::Uuid::now_v7().simple());
        let (it_status, it_body) = page(app, &format!("/it{missing}")).await;
        let (en_status, en_body) = page(app, &missing).await;

        // Clean up before asserting, so a failure leaves no translation behind
        // for another test to read.
        sqlx::query(
            "DELETE FROM locale_string WHERE (language = 'it' AND source = 'Page not found') \
             OR (language = 'en' AND source = 'Go to the home page')",
        )
        .execute(&app.db)
        .await
        .unwrap();
        locale.clear_cache();

        assert_eq!(it_status, StatusCode::NOT_FOUND);
        assert!(
            it_body.contains("Pagina non trovata"),
            "the Italian translation, under /it: {it_body}"
        );
        assert!(
            it_body.contains("Back to the front page"),
            "no Italian translation: the default language's: {it_body}"
        );
        assert!(
            it_body.contains("Search this site"),
            "no translation anywhere (the Italian one is fuzzy): the source: {it_body}"
        );
        assert!(
            it_body.contains(r#"lang="it""#),
            "the page says it is Italian: {it_body}"
        );

        assert_eq!(en_status, StatusCode::NOT_FOUND);
        assert!(
            en_body.contains("Page not found") && !en_body.contains("Pagina non trovata"),
            "the same page without the prefix is English: {en_body}"
        );
        assert!(en_body.contains("Back to the front page"), "{en_body}");
    });
}
