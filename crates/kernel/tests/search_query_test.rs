#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B160: the server search takes any query a visitor types.
//!
//! The query used to be turned into `to_tsquery` text by hand, each word with
//! `:*` appended, so a query holding `&`, `<b>` or a stray quote was tsquery
//! syntax and the page answered 500. It was then read by
//! `websearch_to_tsquery`, which reads punctuation as punctuation: every word
//! must match, "a quoted phrase" is a phrase. That fixed the 500s, but
//! `websearch_to_tsquery` has no prefix operator, so a typed word stopped
//! matching a longer word sharing its start.
//!
//! B307 restores the prefix match without losing B160: the query is parsed
//! by hand again (bare words, phrases, `or`, `-exclusions`), but every
//! lexeme is quoted as a tsquery literal rather than pasted into tsquery
//! syntax, so no character the visitor typed is ever syntax, only `:*` is
//! appended to a bare word for the prefix match. See the tests below named
//! for that.
//!
//! Also here: a query with no word left to search for (`a`, `&`) says so; the
//! results are written once, not twice; and searching asks for `search content`.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{run_test, shared_app};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::role::well_known::ANONYMOUS_ROLE_ID;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The permission test removes a grant from the anonymous role; every other
/// test here searches as that role.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A word no other item in the shared database holds.
fn unique_term(prefix: &str) -> String {
    let id = Uuid::now_v7().simple().to_string();
    format!("{prefix}{}", &id[id.len() - 12..])
}

/// Publish a conference item, deleted again when the test ends.
async fn publish(title: &str, body: &str) {
    let app = shared_app().await;
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02", "field_body": { "value": body } })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("b160 search query test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create");
    let items = std::sync::Arc::clone(app.state.items());
    common::defer_cleanup(move || async move {
        let _ = items.delete(item.id, &admin()).await;
    });
}

/// GET `uri` as an anonymous visitor: the status and the body.
async fn get(uri: &str) -> (StatusCode, String) {
    let app = shared_app().await;
    let response = app
        .request(Request::get(uri).body(Body::empty()).unwrap())
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn search_uri(query: &str) -> String {
    format!("/search?q={}", urlencoding::encode(query))
}

/// How many results the page lists.
fn result_count(html: &str) -> usize {
    html.matches("<article class=\"lens lens--search_result")
        .count()
}

/// The reproduction: `&`, markup, quotes, an apostrophe and non-ASCII letters
/// in the query all answer 200 and find the item, rendered safely.
#[test]
fn special_characters_in_a_query_search_instead_of_failing() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let term = unique_term("zqnoank");
        publish(
            &format!("Noank & Mystic {term}"),
            &format!("<p>Coffee at the café by the {term} harbour, couldn\u{2019}t be better.</p>"),
        )
        .await;

        for query in [
            format!("noank & {term}"),
            format!("<b>{term}"),
            format!("\"mystic {term}\""),
            format!("{term}'s"),
            format!("café {term}"),
            format!("{term} <script>alert(1)</script>"),
        ] {
            let (status, html) = get(&search_uri(&query)).await;
            assert_eq!(status, StatusCode::OK, "{query:?} answered {status}");
            assert_eq!(
                result_count(&html),
                1,
                "{query:?} should find the one item, listed once:\n{html}"
            );
            assert!(
                !html.contains("<script>alert(1)") && !html.contains("<b>zq"),
                "{query:?} must not reach the page as markup"
            );
        }

        // The query is shown back to the visitor escaped once.
        let (_, html) = get(&search_uri(&format!("<b>{term}"))).await;
        assert!(
            html.contains(&format!("&lt;b&gt;{term}")),
            "the query, escaped once, in the summary"
        );
        assert!(!html.contains("&amp;lt;b"), "the query escaped twice");

        // The JSON search takes the same query.
        let (status, body) = get(&format!(
            "/api/v1/search?q={}",
            urlencoding::encode(&format!("noank & {term}"))
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["data"].as_array().map(Vec::len), Some(1), "{json}");
    });
}

/// A word nothing holds is "no results"; a query left with no word to search
/// for says that instead.
#[test]
fn a_miss_and_a_query_with_no_searchable_word_say_which() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let (status, html) = get(&search_uri(&unique_term("zqzzqxjv"))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("No results found"), "{html}");
        assert!(!html.contains("search-too-short"));

        for query in ["a", "&", "it's", "\"\""] {
            let (status, html) = get(&search_uri(query)).await;
            assert_eq!(status, StatusCode::OK, "{query:?} answered {status}");
            assert!(
                html.contains("class=\"search-too-short"),
                "{query:?} should say it has no word to search for:\n{html}"
            );
            assert_eq!(result_count(&html), 0);
        }
    });
}

/// B307: a typed word matches as a prefix again, as it did before B160 (when
/// `websearch_to_tsquery` replaced the hand-built query and lost the prefix
/// operator as a side effect). A word only sharing a prefix is found; one
/// only sharing a suffix is not.
#[test]
fn a_bare_word_matches_a_longer_word_sharing_its_prefix() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let term = unique_term("zqkernel");
        publish(
            "Prefix holder",
            &format!("<p>The {term}trap site covers {term}s and other systems.</p>"),
        )
        .await;

        let (status, html) = get(&search_uri(&term)).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(
            result_count(&html),
            1,
            "{term:?} (a prefix of both words in the body) should find the item:\n{html}"
        );
    });
}

/// `free` finds `freebsd` (a prefix match); `bsd` does not (a suffix is not a
/// prefix).
#[test]
fn a_prefix_match_never_matches_on_a_shared_suffix_alone() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let base = unique_term("zqfree");
        let suffix = unique_term("zqbsd");
        publish(
            "Suffix holder",
            &format!("<p>Running {base}{suffix} today.</p>"),
        )
        .await;

        let (status, prefix_html) = get(&search_uri(&base)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&prefix_html),
            1,
            "the prefix {base:?} should find {base}{suffix}:\n{prefix_html}"
        );

        let (status, suffix_html) = get(&search_uri(&suffix)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&suffix_html),
            0,
            "the suffix {suffix:?} should not find {base}{suffix}, only a prefix matches:\n{suffix_html}"
        );
    });
}

/// A quoted phrase still matches only as that exact phrase: no prefix
/// matching happens inside quotes, so a quoted single word does not match a
/// longer word sharing its start, even though the bare word does.
#[test]
fn a_quoted_phrase_does_not_prefix_match() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let term = unique_term("zqphrase");
        publish(
            "Phrase holder",
            &format!("<p>Reporting on {term}trap news.</p>"),
        )
        .await;

        let (status, bare_html) = get(&search_uri(&term)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&bare_html),
            1,
            "the bare word {term:?} should prefix-match {term}trap:\n{bare_html}"
        );

        let (status, quoted_html) = get(&search_uri(&format!("\"{term}\""))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&quoted_html),
            0,
            "the quoted phrase {term:?} must not prefix-match {term}trap:\n{quoted_html}"
        );

        let (status, exact_phrase_html) = get(&search_uri(&format!("\"{term}trap\""))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&exact_phrase_html),
            1,
            "the exact quoted phrase should still find the item:\n{exact_phrase_html}"
        );
    });
}

/// `-word` still excludes an item holding that word.
#[test]
fn a_leading_dash_still_excludes_a_word() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let term = unique_term("zqinc");
        let excluded = unique_term("zqexc");
        publish(
            "With the excluded word",
            &format!("<p>{term} {excluded} together.</p>"),
        )
        .await;
        publish("Without it", &format!("<p>{term} alone here.</p>")).await;

        let (status, both_html) = get(&search_uri(&term)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result_count(&both_html), 2, "{both_html}");

        let (status, filtered_html) = get(&search_uri(&format!("{term} -{excluded}"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&filtered_html),
            1,
            "-{excluded} should drop the item that holds it:\n{filtered_html}"
        );
    });
}

/// Two leading dashes cancel back out to a plain match, as
/// `websearch_to_tsquery` reads them (each `-` is its own negation, and two
/// negations cancel), rather than excluding the word twice over.
#[test]
fn two_leading_dashes_on_a_word_cancel_back_to_a_plain_match() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let term = unique_term("zqdashcancel");
        let both = unique_term("zqdashboth");
        publish(
            "With both words",
            &format!("<p>{term} {both} together.</p>"),
        )
        .await;
        publish(
            "Without the second word",
            &format!("<p>{term} alone here.</p>"),
        )
        .await;

        let (status, html) = get(&search_uri(&format!("{term} --{both}"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&html),
            1,
            "--{both} should cancel back to requiring {both}, not excluding it:\n{html}"
        );
    });
}

/// `a or b` still matches either.
#[test]
fn or_between_words_still_matches_either() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let first = unique_term("zqeither1");
        let second = unique_term("zqeither2");
        publish("First only", &format!("<p>Just {first} here.</p>")).await;
        publish("Second only", &format!("<p>Just {second} here.</p>")).await;

        let (status, html) = get(&search_uri(&format!("{first} or {second}"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            result_count(&html),
            2,
            "{first:?} or {second:?} should find both items:\n{html}"
        );
    });
}

/// The B160 reproduction inputs, plus the operators `to_tsquery` syntax uses
/// (`:*`, `!`, `(`, a lone quote) all still answer 200: none of it ever
/// reaches `to_tsquery` as anything but the text inside a quoted literal.
#[test]
fn b160_punctuation_and_tsquery_operators_still_answer_200() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let term = unique_term("zqpunct");
        publish("Punctuation holder", &format!("<p>About {term} today.</p>")).await;

        for query in [
            format!("noank & {term}"),
            format!("<b>{term}"),
            "\"".to_string(),
            format!("{term}'s"),
            format!("{term}:*"),
            format!("{term}!"),
            format!("({term})"),
            format!("{term} <script>alert(1)</script>"),
        ] {
            let (status, html) = get(&search_uri(&query)).await;
            assert_eq!(status, StatusCode::OK, "{query:?} answered {status}");
            assert!(
                !html.contains("<script>alert(1)") && !html.contains("<b>zq"),
                "{query:?} must not reach the page as markup"
            );
        }

        // The operator characters attached directly to the word, with no
        // space, must be read as text within it, not swallow the word along
        // with the operator: the item is still found, not just a 200.
        for query in [format!("{term}:*"), format!("{term}!"), format!("({term})")] {
            let (status, html) = get(&search_uri(&query)).await;
            assert_eq!(status, StatusCode::OK, "{query:?} answered {status}");
            assert_eq!(
                result_count(&html),
                1,
                "{query:?} should still find the item, not only answer 200:\n{html}"
            );
        }
    });
}

/// Searching asks for `search content`: without it the page is a 403.
#[test]
fn search_asks_for_search_content() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let app = shared_app().await;

        let granted = trovato_kernel::models::Role::get_permissions(&app.db, ANONYMOUS_ROLE_ID)
            .await
            .unwrap()
            .iter()
            .any(|p| p == "search content");
        assert!(
            granted,
            "the migration grants `search content` to the anonymous role, which holds `access content`"
        );

        app.state
            .roles()
            .remove_permission(ANONYMOUS_ROLE_ID, "search content")
            .await
            .unwrap();
        let roles = std::sync::Arc::clone(app.state.roles());
        common::defer_cleanup(move || async move {
            let _ = roles
                .add_permission(ANONYMOUS_ROLE_ID, "search content")
                .await;
        });
        common::settle_cache_generations().await;
        let (page, _) = get("/search?q=anything").await;
        let (api, _) = get("/api/v1/search?q=anything").await;
        app.state
            .roles()
            .add_permission(ANONYMOUS_ROLE_ID, "search content")
            .await
            .unwrap();
        common::settle_cache_generations().await;

        assert_eq!(
            page,
            StatusCode::FORBIDDEN,
            "the search page without the permission"
        );
        assert_eq!(
            api,
            StatusCode::UNAUTHORIZED,
            "the JSON search refuses an anonymous caller without it"
        );
        let (again, _) = get("/search?q=anything").await;
        assert_eq!(again, StatusCode::OK, "with the permission back");
    });
}

/// B248 — searching also asks for `access content`: a role holding
/// `search content` alone is refused exactly the way one holding neither is,
/// because a result it could never view is not a result it should be told
/// matched.
#[test]
fn search_without_access_content_is_refused_the_same_way_as_without_search_content() {
    run_test(async {
        common::hold_until_cleanup(SERIAL.lock().await);
        let app = shared_app().await;

        let granted = trovato_kernel::models::Role::get_permissions(&app.db, ANONYMOUS_ROLE_ID)
            .await
            .unwrap()
            .iter()
            .any(|p| p == "access content");
        assert!(
            granted,
            "the anonymous role holds `access content` by default in a fresh database"
        );

        app.state
            .roles()
            .remove_permission(ANONYMOUS_ROLE_ID, "access content")
            .await
            .unwrap();
        let roles = std::sync::Arc::clone(app.state.roles());
        common::defer_cleanup(move || async move {
            let _ = roles
                .add_permission(ANONYMOUS_ROLE_ID, "access content")
                .await;
        });
        common::settle_cache_generations().await;
        // Still holds `search content` throughout — only `access content` is gone.
        let (page, _) = get("/search?q=anything").await;
        let (api, _) = get("/api/v1/search?q=anything").await;
        app.state
            .roles()
            .add_permission(ANONYMOUS_ROLE_ID, "access content")
            .await
            .unwrap();
        common::settle_cache_generations().await;

        assert_eq!(
            page,
            StatusCode::FORBIDDEN,
            "the search page without `access content`, same as without `search content`"
        );
        assert_eq!(
            api,
            StatusCode::UNAUTHORIZED,
            "the JSON search refuses an anonymous caller without `access content` too"
        );
        let (again, _) = get("/search?q=anything").await;
        assert_eq!(again, StatusCode::OK, "with the permission back");
    });
}
