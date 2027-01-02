//! The cache tag vocabulary, and the per-request collector that records what
//! a response was built from.
//!
//! Six kinds of tag: [`SITE`] (added by the `edge_cache` middleware to
//! every response it marks public: menus, tiles, aliases, settings, theme
//! and language all render on every page, so nothing else needs to ask for
//! it), [`ITEMS`] (a response that ran a gather query), [`PROFILES`]
//! (one whose gather lists accounts' profiles), [`item_tag`] (one
//! per item loaded while serving a response), [`file_tag`] (a file and every
//! derivative of it), a display configuration's (`lens:<item_type>.<lens>` on
//! the main site, `lens:<site>/<item_type>.<lens>` on another, [`record_tag`]),
//! and [`search_tag`] (a page of a site's search results). [`record_item`] and
//! [`record_items`] add to whichever collector [`scope`] opened for the
//! current task; outside one (cron, the queue worker, a command line
//! process) they are a no-op.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};

use uuid::Uuid;

/// Every response the `edge_cache` middleware marks public carries this: it
/// rendered menus, tiles, aliases, site settings, the theme and the language,
/// all of which are present on every page.
pub const SITE: &str = "site";

/// A response that ran a gather query carries this.
pub const ITEMS: &str = "items";

/// A response that ran a gather query which lists profiles, or translations,
/// which may be of one, carries this beside [`ITEMS`]: whether a profile is
/// listed follows its account's state, and a change of that leaves every other
/// listing as it is.
pub const PROFILES: &str = "profiles";

/// The tag for one item.
pub fn item_tag(id: Uuid) -> String {
    format!("item:{id}")
}

/// The tag of a page of search results of the site `site`: what its items are
/// found by, or in which order, changed.
pub fn search_tag(site: Uuid) -> String {
    format!("search:{site}")
}

/// The tag of every response of the site `site`, on a server of several: what a
/// write that belongs to one site purges ([`super::purge_of_site`]).
pub fn of_site_tag(site: Uuid) -> String {
    format!("site:{site}")
}

/// The tag for the file stored at `uri`, carried by its own public answer and by
/// each of its derivatives': the path of its address, percent encoded, so it
/// holds no space or comma to be read as two tags.
pub fn file_tag(uri: &str) -> String {
    let path = uri.strip_prefix("local://").unwrap_or(uri);
    format!("/files/{}", crate::services::image_style::encode_path(path))
}

tokio::task_local! {
    static COLLECTOR: Arc<Mutex<BTreeSet<String>>>;
}

/// Run `fut` with `tags` as the collector in scope. The `edge_cache`
/// middleware reads `tags` after `fut` resolves.
pub async fn scope<F: Future>(tags: Arc<Mutex<BTreeSet<String>>>, fut: F) -> F::Output {
    COLLECTOR.scope(tags, fut).await
}

fn record(tag: impl Into<String>) {
    let _ = COLLECTOR.try_with(|collector| {
        if let Ok(mut set) = collector.lock() {
            set.insert(tag.into());
        }
    });
}

/// Record that this response loaded item `id`.
pub fn record_item(id: Uuid) {
    record(item_tag(id));
}

/// Record that this response ran a gather query.
pub fn record_items() {
    record(ITEMS);
}

/// Record that this response ran a gather query that lists profiles.
pub fn record_profiles() {
    record(PROFILES);
}

/// Record a display configuration tag this response was drawn with
/// ([`crate::display::plan::lens_tag`]), so saving that configuration purges this
/// response and no other.
pub fn record_tag(tag: &str) {
    record(tag);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn item_tag_format() {
        let id = Uuid::nil();
        assert_eq!(item_tag(id), format!("item:{id}"));
    }

    #[tokio::test]
    async fn recording_outside_a_scope_is_a_no_op() {
        // No active collector: nothing panics, nothing is recorded anywhere
        // reachable.
        record_item(Uuid::nil());
        record_items();
    }

    #[tokio::test]
    async fn recording_inside_a_scope_lands_in_the_collector() {
        let collector = Arc::new(Mutex::new(BTreeSet::new()));
        let id = Uuid::now_v7();
        scope(collector.clone(), async {
            record_item(id);
            record_items();
            record_items();
        })
        .await;
        let collected = collector.lock().unwrap().clone();
        assert_eq!(collected, BTreeSet::from([item_tag(id), ITEMS.to_string()]));
    }

    #[tokio::test]
    async fn a_nested_scope_does_not_leak_into_the_outer_one() {
        let outer = Arc::new(Mutex::new(BTreeSet::new()));
        scope(outer.clone(), async {
            let inner = Arc::new(Mutex::new(BTreeSet::new()));
            scope(inner.clone(), async {
                record_items();
            })
            .await;
            assert_eq!(inner.lock().unwrap().len(), 1);
            // Back in the outer scope, nothing recorded.
            assert!(outer.lock().unwrap().is_empty());
        })
        .await;
    }
}
