#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every public page under `/it/` is Italian (B397): a plugin's page, the
//! search page, the error pages, and the sign in form's "Remember me" box.
//!
//! A site with English and Italian found `/it/contact` rendered with
//! `lang="en"` and the title "Contact", and `/it/search` with an English
//! title. Each case below asks for one page under `/it/` against an app with
//! English (the default, unprefixed) and Italian (prefix `it`) enabled and an
//! Italian catalog entry for every string it checks, and asserts the page
//! says it is Italian (`<html lang="it">`), has the Italian `<title>`, and
//! shows none of the English it would otherwise show.
//!
//! The last test is the guard for the contact plugin: every interface string
//! in `plugins/trovato_contact/src/lib.rs` the kernel prints for it (the page
//! title, the form's labels and button) has an Italian entry in [`ITALIAN_PO`],
//! and none of them may show in English on the plugin's pages under `/it/`.
//!
//! Requires Postgres, Redis, and `plugins/trovato_contact/trovato_contact.wasm`
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::TestApp;

const CONTACT: &str = "trovato_contact";

const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// The Italian catalog, as a translator would send it: one entry for every
/// string a test here checks.
const ITALIAN_PO: &str = r#"
msgid ""
msgstr ""
"Language: it\n"

msgid "Contact"
msgstr "Contatto"

msgid "Your name"
msgstr "Il tuo nome"

msgid "Your email"
msgstr "La tua email"

msgid "Subject"
msgstr "Oggetto"

msgid "Message"
msgstr "Messaggio"

msgid "Attach a copy of my message as a file"
msgstr "Allega una copia del messaggio come file"

msgid "Send message"
msgstr "Invia il messaggio"

msgid "Message sent"
msgstr "Messaggio inviato"

msgid "That email address does not look right."
msgstr "Questo indirizzo email non sembra corretto."

msgid "Your name is longer than 100 characters."
msgstr "Il tuo nome supera i 100 caratteri."

msgid "Your subject is longer than 200 characters."
msgstr "L'oggetto supera i 200 caratteri."

msgid "Your message is longer than 10000 characters."
msgstr "Il messaggio supera i 10000 caratteri."

msgid "{title} is required."
msgstr "Il campo {title} è obbligatorio."

msgid "Search"
msgstr "Cerca"

msgid "Search: {query}"
msgstr "Cerca: {query}"

msgid "Page not found"
msgstr "Pagina non trovata"

msgid "Access denied"
msgstr "Accesso negato"

msgid "Invalid or missing CSRF token. Reload the page and try again."
msgstr "Token di sicurezza mancante o non valido. Ricarica la pagina e riprova."

msgid "Remember me"
msgstr "Ricordami"

msgid "Keeps you signed in on this device for 24 hours after your last visit, using a cookie, even if you close the browser."
msgstr "Resti connesso su questo dispositivo per 24 ore dopo la tua ultima visita, con un cookie, anche se chiudi il browser."

msgid "Too many requests"
msgstr "Troppe richieste"

msgid "Rate limit exceeded for {category}. Retry after {retry_after_secs}s."
msgstr "Troppe richieste. Riprova tra {retry_after_secs} secondi."
"#;

/// Install-wide: the Italian catalog rows this file writes. Every test holds
/// it alone from the import until its cleanup has put the rows back, so a
/// second process of this binary (the flake gate runs two) never deletes a
/// row another is reading.
static CATALOG: common::SiteLock = common::SiteLock::new("b397_italian_catalog");

/// The contact plugin's `plugin_status` row, held while the app is built (it
/// installs the plugin, then loads it), as `contact_form_test` does.
static PLUGIN_STATUS: common::SiteLock = common::SiteLock::new("plugin:trovato_contact");

/// `access site-wide contact form` on the anonymous role, which
/// `contact_form_test` revokes holding this for writing.
static GRANTS: common::SiteLock = common::SiteLock::new("contact_form_grants");

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// One app for the file, with the locale plugin (its locale service exists
/// only on an app built with it enabled), the contact plugin, and the
/// rate-limit layers where `main.rs` has them.
///
/// Built off-thread on the shared runtime: building compiles every plugin's
/// wasm and its future is not `Send`. Built after the shared app, so the
/// locale service Rust-built text reads (`i18n::set_locale`) is this app's.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let shared = common::shared_app().await;
                common::ensure_plugin_tables(shared, "trovato_locale");
                shared.ensure_plugin_enabled("trovato_locale").await;
                PLUGIN_STATUS
                    .hold_while(async {
                        trovato_kernel::plugin::status::install_plugin(
                            &shared.db, CONTACT, "0.100.0",
                        )
                        .await
                        .unwrap_or_else(|e| panic!("failed to install '{CONTACT}': {e:#}"));
                        TestApp::with_rate_limits(|config| {
                            if std::env::var_os("PLUGINS_DIR").is_none() {
                                config.plugins_dirs = vec![common::project_root().join("plugins")];
                            }
                        })
                        .await
                    })
                    .await
            })
        })
        .join()
        .expect("B397 app init thread panicked")
    })
}

/// Import [`ITALIAN_PO`] into the app's catalog, and put every row it touched
/// back as it was when the test ends.
async fn italian_catalog(app: &TestApp) {
    CATALOG.hold().await;
    let locale = app
        .state
        .locale()
        .expect("trovato_locale is enabled, so the app has a locale service")
        .clone();
    let entries = trovato_kernel::i18n::po::parse(ITALIAN_PO).unwrap();
    let mut before: Vec<(String, String, Option<String>)> = Vec::new();
    for (source, _, context) in &entries {
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT translation FROM locale_string \
             WHERE language = 'it' AND source = $1 AND context = $2",
        )
        .bind(source)
        .bind(context)
        .fetch_optional(&app.db)
        .await
        .unwrap();
        before.push((source.clone(), context.clone(), existing));
    }
    let db = app.db.clone();
    let cleanup_locale = locale.clone();
    common::defer_cleanup(move || async move {
        for (source, context, existing) in before {
            match existing {
                Some(translation) => sqlx::query(
                    "UPDATE locale_string SET translation = $3 \
                     WHERE language = 'it' AND source = $1 AND context = $2",
                )
                .bind(&source)
                .bind(&context)
                .bind(&translation)
                .execute(&db)
                .await
                .ok(),
                None => sqlx::query(
                    "DELETE FROM locale_string \
                     WHERE language = 'it' AND source = $1 AND context = $2",
                )
                .bind(&source)
                .bind(&context)
                .execute(&db)
                .await
                .ok(),
            };
        }
        cleanup_locale.clear_cache();
    });
    locale.import_translations("it", &entries).await.unwrap();
}

/// What a browser gets for `request`: status and body.
async fn fetch(
    app: &TestApp,
    request: Request<Body>,
    cookies: &str,
) -> (StatusCode, String, String) {
    let response = if cookies.is_empty() {
        app.request(request).await
    } else {
        app.request_with_cookies(request, cookies).await
    };
    let status = response.status();
    let cookies = common::extract_cookies(&response);
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        cookies,
    )
}

fn get(path: &str, ip: &str) -> Request<Body> {
    Request::get(path)
        .header(header::ACCEPT, BROWSER)
        .header("x-forwarded-for", ip)
        .body(Body::empty())
        .unwrap()
}

fn fresh_ip() -> String {
    common::test_ip_for(&uuid::Uuid::now_v7().to_string())
}

/// The text of the page's `<title>`.
fn title_of(html: &str) -> &str {
    let start = html.find("<title>").expect("a <title>") + "<title>".len();
    let end = start + html[start..].find("</title>").expect("a </title>");
    &html[start..end]
}

/// The page's visible text: no tags, no script or style.
fn visible_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        out.push(' ');
        let after = &rest[open..];
        let skip_to = ["script", "style"].iter().find_map(|tag| {
            after
                .get(1..=tag.len())
                .filter(|t| t.eq_ignore_ascii_case(tag))
                .and_then(|_| after.find(&format!("</{tag}>")).map(|e| e + tag.len() + 3))
        });
        let end = match skip_to {
            Some(end) => end,
            None => after.find('>').map_or(after.len(), |e| e + 1),
        };
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// The three things every case asserts: the page says it is Italian, its
/// title is `title`, and none of `english` shows.
fn assert_italian(case: &str, html: &str, title: &str, english: &[&str]) {
    assert!(
        html.contains(r#"<html lang="it""#),
        "{case}: the page must say it is Italian: {html}"
    );
    assert!(
        title_of(html).contains(title),
        "{case}: the title must be {title:?}, was {:?}",
        title_of(html)
    );
    let text = visible_text(html);
    for word in english {
        assert!(
            !text.contains(word) && !title_of(html).contains(word),
            "{case}: {word:?} is shown in English: {text}"
        );
    }
}

/// The value of the hidden input `name` in `html`.
fn hidden(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}" value=""#);
    let start = html
        .find(&needle)
        .unwrap_or_else(|| panic!("no {name} in the form: {html}"))
        + needle.len();
    let end = start + html[start..].find('"').expect("value end");
    html[start..end].to_string()
}

/// The box asks for consent to a longer cookie, so a visitor has to be able to
/// read what it does.
#[test]
fn the_sign_in_forms_remember_me_is_italian() {
    common::run_test(async {
        let app = app();
        italian_catalog(app).await;
        let (status, html, _) = fetch(app, get("/it/user/login", &fresh_ip()), "").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let form = visible_text(common::form_in(&html, "user_login").expect("the sign in form"));
        for italian in [
            "Ricordami",
            "Resti connesso su questo dispositivo per 24 ore dopo la tua ultima visita, con un cookie, anche se chiudi il browser.",
        ] {
            assert!(form.contains(italian), "{italian:?} is not shown: {form}");
        }
        for english in ["Remember me", "Keeps you signed in"] {
            assert!(!form.contains(english), "{english:?} is shown: {form}");
        }
    });
}

#[test]
fn the_contact_page_under_it_is_italian() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let app = app();
        italian_catalog(app).await;

        let (status, html, _) = fetch(app, get("/it/contact", &fresh_ip()), "").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_italian(
            "/it/contact",
            &html,
            "Contatto",
            &["Your name", "Your email", "Send message", "Attach a copy"],
        );
        assert!(
            html.contains(r#"<h1 class="page-title">Contatto</h1>"#),
            "the heading is the Italian title: {html}"
        );
        for italian in ["Il tuo nome", "La tua email", "Invia il messaggio"] {
            assert!(html.contains(italian), "{italian:?} on the form: {html}");
        }
    });
}

#[test]
fn the_search_page_under_it_is_italian() {
    common::run_test(async {
        let app = app();
        italian_catalog(app).await;

        let (status, html, _) = fetch(app, get("/it/search", &fresh_ip()), "").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_italian("/it/search", &html, "Cerca", &[]);
        assert_search_page_is_italian("/it/search", &html);
        assert!(
            !title_of(&html).contains("Search"),
            "the title is not English: {:?}",
            title_of(&html)
        );

        let (status, html, _) = fetch(app, get("/it/search?q=prova", &fresh_ip()), "").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_italian("/it/search?q=prova", &html, "Cerca: prova", &[]);
        assert_search_page_is_italian("/it/search?q=prova", &html);
        assert!(
            !title_of(&html).contains("Search"),
            "the title is not English: {:?}",
            title_of(&html)
        );
    });
}

/// A path no route matches is a bare 404 from the router, whose only text is
/// HTTP's reason phrase, "Not Found": under the Italian heading it must not
/// show in English either.
/// The search page's own words: its heading is the Italian one, and no
/// element's whole text is the English "Search" (the heading, a button).
/// Longer English strings the catalog has no Italian for ("Search files")
/// may show.
fn assert_search_page_is_italian(case: &str, html: &str) {
    assert!(
        html.contains("<h1>Cerca</h1>"),
        "{case}: the heading is Italian: {html}"
    );
    assert!(
        !html.contains(">Search<"),
        "{case}: \"Search\" is shown in English: {html}"
    );
}

#[test]
fn the_not_found_page_under_it_is_italian() {
    common::run_test(async {
        let app = app();
        italian_catalog(app).await;

        let path = format!("/it/b397-nonexistent-{}", uuid::Uuid::now_v7().simple());
        let (status, html, _) = fetch(app, get(&path, &fresh_ip()), "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{html}");
        assert_italian(
            "/it/nonexistent",
            &html,
            "Pagina non trovata",
            &["Page not found", "Not Found"],
        );
    });
}

#[test]
fn a_bad_csrf_token_under_it_is_refused_in_italian() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let app = app();
        italian_catalog(app).await;

        let ip = fresh_ip();
        let (status, form, cookies) = fetch(app, get("/it/contact", &ip), "").await;
        assert_eq!(status, StatusCode::OK, "{form}");
        let body = format!(
            "_token=not-a-real-token&_form_build_id={}&name=Ada&email=ada%40example.test\
             &subject=B397&message=ciao",
            hidden(&form, "_form_build_id")
        );
        let post = Request::post("/it/contact")
            .header(header::ACCEPT, BROWSER)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &ip)
            .body(Body::from(body))
            .unwrap();
        let (status, html, _) = fetch(app, post, &cookies).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{html}");
        assert_italian(
            "POST /it/contact with a bad token",
            &html,
            "Accesso negato",
            &["Access denied", "Invalid or missing CSRF token"],
        );
        assert!(
            html.contains("Token di sicurezza mancante o non valido"),
            "the Italian message: {html}"
        );
    });
}

#[test]
fn a_rate_limited_request_under_it_is_refused_in_italian() {
    common::run_test(async {
        let app = app();
        italian_catalog(app).await;

        let (limit, _) = app.state.rate_limiter().config().bucket("login").unwrap();
        let ip = fresh_ip();
        let mut last = None;
        for _ in 0..=limit {
            let post = Request::post("/it/user/login")
                .header(header::ACCEPT, BROWSER)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .unwrap();
            last = Some(fetch(app, post, "").await);
        }
        let (status, html, _) = last.unwrap();
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{html}");
        assert_italian(
            "a rate limited POST /it/user/login",
            &html,
            "Troppe richieste",
            &["Too many requests", "Rate limit exceeded"],
        );
        assert!(html.contains("Riprova tra"), "the Italian message: {html}");
    });
}

/// Every interface string of the contact plugin the kernel prints for it, read
/// from the plugin's source: its page titles (`ApiResponse::themed`, the menu
/// routes' `.title`), its form's titles, descriptions, placeholders and
/// button, and the sentences it keeps in its `mod s` (its validation
/// messages). The sentences of the page bodies it writes itself are its own
/// HTML, which the kernel serves as written.
fn contact_plugin_strings() -> Vec<String> {
    let source =
        std::fs::read_to_string(common::project_root().join("plugins/trovato_contact/src/lib.rs"))
            .expect("the contact plugin's source");
    let mut found = Vec::new();
    let literal_after = |marker: &str, found: &mut Vec<String>| {
        for (at, _) in source.match_indices(marker) {
            let rest = &source[at + marker.len()..];
            let Some(open) = rest.find('"') else { continue };
            // The literal must follow the marker directly, past spaces and a
            // status argument (`themed_with_status(500, "..."`).
            let between = &rest[..open];
            if !between
                .chars()
                .all(|c| c.is_ascii_whitespace() || c.is_ascii_digit() || c == ',')
            {
                continue;
            }
            let rest = &rest[open + 1..];
            let close = rest.find('"').expect("a closing quote");
            found.push(rest[..close].to_string());
        }
    };
    literal_after("ApiResponse::themed(", &mut found);
    literal_after("ApiResponse::themed_with_status(", &mut found);
    literal_after(".title(", &mut found);
    literal_after(r#""title":"#, &mut found);
    literal_after(r#""description":"#, &mut found);
    literal_after(r#""placeholder":"#, &mut found);
    literal_after(r#""type": "submit", "value":"#, &mut found);
    if let Some(at) = source.find("\nmod s {") {
        let block = &source[at..];
        let block = &block[..block.find("\n}").expect("the end of mod s")];
        for (at, _) in block.match_indices("&str = \"") {
            let rest = &block[at + "&str = \"".len()..];
            found.push(rest[..rest.find('"').expect("a closing quote")].to_string());
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_interface_string_of_the_contact_plugin_shows_in_english_under_it() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let app = app();
        italian_catalog(app).await;

        let strings = contact_plugin_strings();
        for expected in [
            "Contact",
            "Your name",
            "Send message",
            "Message sent",
            "That email address does not look right.",
            "Your message is longer than 10000 characters.",
        ] {
            assert!(
                strings.iter().any(|s| s == expected),
                "the guard must read {expected:?} out of the plugin's source: {strings:?}"
            );
        }
        let catalog = trovato_kernel::i18n::po::parse(ITALIAN_PO).unwrap();
        for string in &strings {
            assert!(
                catalog.iter().any(|(source, _, _)| source == string),
                "{string:?} is an interface string of the contact plugin with no Italian \
                 entry in this file's catalog: add one"
            );
        }
        let english: Vec<&str> = strings.iter().map(String::as_str).collect();

        let ip = fresh_ip();
        let (status, form, cookies) = fetch(app, get("/it/contact", &ip), "").await;
        assert_eq!(status, StatusCode::OK, "{form}");
        assert_italian("/it/contact", &form, "Contatto", &english);
        assert_no_english_placeholder(&form, &english);

        // The form again, with the kernel's error and every one of the
        // plugin's on it.
        let body = format!(
            "_token={}&_form_build_id={}&name={}&email=not-an-address&subject={}&message=",
            hidden(&form, "_token"),
            hidden(&form, "_form_build_id"),
            "n".repeat(101),
            "s".repeat(201),
        );
        let post = Request::post("/it/contact")
            .header(header::ACCEPT, BROWSER)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &ip)
            .body(Body::from(body))
            .unwrap();
        let (status, html, _) = fetch(app, post, &cookies).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{html}");
        let mut english_errors = english.clone();
        english_errors.extend(["is required.", "does not look right", "longer than"]);
        assert_italian(
            "the contact form with errors",
            &html,
            "Contatto",
            &english_errors,
        );
        assert_no_english_placeholder(&html, &english);
        assert!(
            html.contains("Il campo Messaggio è obbligatorio."),
            "the kernel's required message, in Italian with the Italian label: {html}"
        );
        for italian in [
            "Questo indirizzo email non sembra corretto.",
            "Il tuo nome supera i 100 caratteri.",
            "L&#x27;oggetto supera i 200 caratteri.",
        ] {
            assert!(
                html.contains(italian),
                "the plugin's own check, in Italian: {italian:?} in {html}"
            );
        }
    });
}

/// No input of `html` has any of `english` as its placeholder, which the
/// page's visible text leaves out.
fn assert_no_english_placeholder(html: &str, english: &[&str]) {
    for word in english {
        assert!(
            !html.contains(&format!(r#"placeholder="{word}""#)),
            "{word:?} is a placeholder in English: {html}"
        );
    }
}
