#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What showing profiles costs a page that shows none (BG11 part 14): nothing. The page
//! of a person reads their profile only where the site opened a field of it to the
//! viewer, and no other page with a person's name reads one.
//!
//! A binary of its own: it has the one subscriber that counts statements.
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use std::sync::{Arc, Mutex, Once};

use axum::http::StatusCode;
use common::run_test;
use profile_site::{Person, ProfileSite, TOWN};
use serde_json::json;

tokio::task_local! {
    /// The statements run by the task that set it.
    static STATEMENTS: Arc<Mutex<Vec<String>>>;
}

/// Keeps the text of every statement a counted task runs.
struct KeepStatements;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for KeepStatements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        /// The summary, and the whole text where the summary is cut.
        #[derive(Default)]
        struct Text(String);
        impl tracing::field::Visit for Text {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if ["summary", "db.statement"].contains(&field.name()) {
                    self.0.push_str(value);
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        if event.metadata().target() == "sqlx::query" {
            let mut text = Text::default();
            event.record(&mut text);
            let _ = STATEMENTS.try_with(|kept| kept.lock().unwrap().push(text.0));
        }
    }
}

/// The statements that `person`'s visit to `path` runs, once what a first visit warms is
/// warm, and the page. Of a few visits the one that ran the fewest: word that an account
/// changed reaches the server's own caches a moment after the change, and makes one of
/// them read the account again. What a page runs itself, each visit runs.
async fn visit(site: &ProfileSite, person: &Person, path: &str) -> (Vec<String>, String) {
    static SUBSCRIBER: Once = Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::{Layer, filter::dynamic_filter_fn};
        let counted = dynamic_filter_fn(|meta, _| {
            meta.target() == "sqlx::query" && STATEMENTS.try_with(|_| ()).is_ok()
        });
        common::set_global_subscriber(
            tracing_subscriber::registry().with(KeepStatements.with_filter(counted)),
        )
        .expect("the only subscriber in this binary");
    });
    // Word of what was just written drops what a cache holds when it comes, which on a
    // busy machine is during the visits that are counted.
    let within = std::time::Duration::from_secs(120);
    assert!(
        trovato_kernel::cache::generation::settled(within).await,
        "the server's own caches heard of every write"
    );
    for _ in 0..3 {
        site.get(&person.cookies, path).await;
    }
    let mut visits = Vec::new();
    for _ in 0..4 {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let asked = site.get(&person.cookies, path);
        let (status, _, html) = STATEMENTS.scope(Arc::clone(&kept), asked).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let kept = kept.lock().unwrap().clone();
        assert!(!kept.is_empty(), "{path}: nothing was counted");
        visits.push((kept, html));
    }
    let fewest = visits.iter().min_by_key(|(kept, _)| kept.len());
    let fewest = fewest.expect("a visit").clone();
    // What only some visits run is that one read of the account, and nothing else.
    for (kept, _) in &visits {
        let mut more = kept.clone();
        for statement in &fewest.0 {
            if let Some(at) = more.iter().position(|s| s == statement) {
                more.remove(at);
            }
        }
        assert!(
            more.len() <= 1 && more.iter().all(|s| s.starts_with("SELECT * FROM users")),
            "{path}: one visit in four runs more: {more:#?}"
        );
    }
    fewest
}

/// Those of `statements` that read an item.
fn of_items(statements: &[String]) -> Vec<&String> {
    let reads = |s: &&String| s.contains("FROM item ") || s.contains("author_id");
    statements.iter().filter(reads).collect()
}

/// A person's page where nothing of the profile is open to the viewer reads no profile,
/// and runs what it ran before the site gave its profiles fields. One field that is open
/// shows that a profile read would have been counted.
#[test]
fn a_page_that_shows_no_profile_field_reads_no_profile() {
    run_test(async {
        let site = ProfileSite::plain("pfcost").await;
        let ada = site.newcomer("pf_cost").await;
        let bert = site.newcomer("pf_cost").await;
        let page = format!("/user/{}", ada.id);
        let (shipped, _) = visit(&site, &bert, &page).await;
        assert_eq!(of_items(&shipped), [""; 0], "as shipped");
        let (own, _) = visit(&site, &ada, &page).await;
        assert_eq!(of_items(&own), [""; 0], "her own, as shipped");

        site.add_field("field_town", "private").await;
        site.tell(&ada, json!({ "field_town": TOWN })).await;
        let (closed, html) = visit(&site, &bert, &page).await;
        assert!(!html.contains(TOWN));
        assert_eq!(closed, shipped, "one more field, and it is private");

        site.show_to("field_town", json!("members")).await.unwrap();
        let (open, html) = visit(&site, &bert, &page).await;
        assert!(html.contains(TOWN));
        assert_ne!(of_items(&open), [""; 0], "the profile is read");
    });
}
