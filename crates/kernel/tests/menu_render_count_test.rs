// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a site's menus cost, whatever they hold: two menus of 1,000 links run
//! the statements two menus of 3 do.
//!
//! Half the links lead to a page, by its address or by `/item/{id}`, since a
//! statement for each such link is what a small menu would not show. Counted
//! are a cold page's menus in the site's language and in a second one, for a
//! visitor and an administrator, and the cards of the `docs` menu; the screens
//! that read the links (the menu screens and the item form) are compared.
//!
//! Each menu is on a site of its own, so no other test's link is counted.
//! Requires Postgres and Redis.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};

use axum::body::to_bytes;
use axum::http::{Request, StatusCode, header};
use common::menu_links::Link;
use common::own_site::{OwnSite, host_app, own_site};
use common::{defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::menu::MenuTreeLink;
use trovato_kernel::menu::docs::{CardLink, cards};
use trovato_kernel::menu::navigation::site_menus;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The two sites, made by the first test that needs them and used by every one that
/// runs beside it. Held by one test at a time: the menus are cached in the process,
/// and a test that clears them makes another's page read them again.
static SITES: tokio::sync::Mutex<Option<Arc<[Site; 2]>>> = tokio::sync::Mutex::const_new(None);

/// How many tests of this process use the sites or wait for them.
static USERS: AtomicUsize = AtomicUsize::new(0);

/// How many links a small menu and a large one hold.
const SIZES: [usize; 2] = [3, 1_000];

// =============================================================================
// Counting
// =============================================================================

tokio::task_local! {
    /// The statements run by the task that set it.
    static STATEMENTS: Arc<Mutex<Vec<String>>>;
}

/// Keeps the summary of every statement a counted task runs.
struct KeepStatements;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for KeepStatements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        #[derive(Default)]
        struct Summary(String);
        impl tracing::field::Visit for Summary {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "summary" {
                    self.0 = value.to_string();
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        if event.metadata().target() == "sqlx::query" {
            let mut summary = Summary::default();
            event.record(&mut summary);
            let _ = STATEMENTS.try_with(|kept| kept.lock().unwrap().push(summary.0));
        }
    }
}

/// Run `work` and return the statements it ran.
async fn statements_of<F: std::future::Future>(work: F) -> (F::Output, Vec<String>) {
    // The binary's one global subscriber: a scoped one can miss the first
    // statement of a callsite whose interest was cached before it existed.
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
    let kept = Arc::new(Mutex::new(Vec::new()));
    let output = STATEMENTS.scope(Arc::clone(&kept), work).await;
    let kept = kept.lock().unwrap().clone();
    (output, kept)
}

// =============================================================================
// The sites
// =============================================================================

/// A site whose `main` and `docs` menus hold as many links each.
struct Site {
    own: OwnSite,
    owner: Uuid,
    /// A page the menus link to.
    page: Uuid,
}

/// Where the link `n` of a menu leads: one in four each to a page by its
/// address, to a page by its id, to a path and to another site. A link at the
/// top (every tenth) takes all four in turn too.
fn path_of(n: usize, pages: &[(Uuid, String)]) -> String {
    match (n / 10 + n % 10) % 4 {
        0 => pages[n].1.clone(),
        1 => format!("/item/{}", pages[n].0),
        2 => format!("/path-{n}?from=menu#part"),
        _ => format!("https://example.org/{n}"),
    }
}

/// Make a site whose two menus hold `count` links each, every page they lead to
/// with an address and an Italian translation.
async fn site(count: usize) -> Site {
    let app = host_app();
    let own = own_site(&format!("bg15u-count-{count}")).await;
    common::ensure_translation_table(app);
    app.ensure_plugin_enabled("trovato_content_translation")
        .await;
    let owner: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
            .bind(own.tenant)
            .fetch_one(&app.db)
            .await
            .expect("the site's owner");
    let item_type = format!("bg15u_{}", &Uuid::now_v7().simple().to_string()[16..]);
    let (pool, owned) = (app.db.clone(), item_type.clone());
    let registry = Arc::clone(app.state.content_types());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            sqlx::query(sql)
                .bind(&owned)
                .execute(&pool)
                .await
                .expect("remove the pages and their type");
        }
        registry.invalidate(&owned);
    });
    app.state
        .content_types()
        .replace(
            &item_type,
            "BG15u page",
            None,
            json!({ "fields": [
                { "field_name": "field_body", "field_type": "TextLong", "label": "Body" },
            ] }),
        )
        .await
        .expect("make the page type");

    let ids: Vec<Uuid> = (0..count).map(|_| Uuid::now_v7()).collect();
    let addresses: Vec<String> = ids
        .iter()
        .map(|id| format!("/count-{}", id.simple()))
        .collect();
    let titles: Vec<String> = (0..count).map(|n| format!("Link {n}")).collect();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                           fields, tenant_id) \
         SELECT id, $3, title, 1, $4, 0, 0, $5, \
                '{\"field_body\": {\"value\": \"<p>Words.</p>\", \"format\": \"full_html\"}}', $6 \
         FROM unnest($1::uuid[], $2::text[]) AS p (id, title)",
    )
    .bind(&ids)
    .bind(&titles)
    .bind(&item_type)
    .bind(owner)
    .bind(LIVE_STAGE_ID)
    .bind(own.tenant)
    .execute(&app.db)
    .await
    .expect("make the pages");
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, \
                                tenant_id) \
         SELECT gen_random_uuid(), '/item/' || id, alias, language, $3, 0, 0, $4 \
         FROM unnest($1::uuid[], $2::text[]) AS p (id, alias), \
              unnest(ARRAY['en', 'it']) AS language",
    )
    .bind(&ids)
    .bind(&addresses)
    .bind(LIVE_STAGE_ID)
    .bind(own.tenant)
    .execute(&app.db)
    .await
    .expect("give the pages an address");
    sqlx::query(
        "SELECT count(translation_into_item(id, 'it', 'IT ' || title, '{}', 0, 0, false, 0)) \
         FROM unnest($1::uuid[], $2::text[]) AS p (id, title)",
    )
    .bind(&ids)
    .bind(&titles)
    .execute(&app.db)
    .await
    .expect("translate the pages");

    // The links every new site is given.
    sqlx::query(common::menu_links::REMOVE_OF_SITE)
        .bind(own.tenant)
        .execute(&app.db)
        .await
        .expect("empty the site's menus");
    let pages: Vec<(Uuid, String)> = ids.into_iter().zip(addresses).collect();
    for menu in ["main", "docs"] {
        let mut links: Vec<Link> = Vec::new();
        for (n, title) in titles.iter().enumerate() {
            // Ten to a branch, the last of them under the one before it.
            let parent_id = match n % 10 {
                0 => None,
                9 => Some(links[n - 1].id),
                under => Some(links[n - under].id),
            };
            links.push(Link {
                parent_id,
                weight: i32::try_from(n).unwrap(),
                ..Link::new(own.tenant, menu, &path_of(n, &pages), title)
            });
        }
        common::menu_links::put(&app.db, &links).await;
    }
    Site {
        own,
        owner,
        page: pages[0].0,
    }
}

/// The turn of this test with the two sites, [`SIZES`] links to a menu, until its
/// cleanups have run. The test that made them removes them, once no test is left
/// that waits for them.
async fn sites() -> Arc<[Site; 2]> {
    // Another process on the same Redis clears the caches whenever it likes, and what it
    // cleared within a count would be counted. This server, which no other test uses, is
    // not to hear of it: each count clears what it must find cold itself.
    trovato_kernel::cache::generation::set_poll_interval_for_tests(std::time::Duration::from_secs(
        24 * 60 * 60,
    ));
    USERS.fetch_add(1, Ordering::SeqCst);
    // The turn the removal is made in, given back when it is done.
    let removal = Arc::new(Mutex::new(None));
    let last = Arc::clone(&removal);
    defer_cleanup(move || async move {
        last.lock().unwrap().take();
        USERS.fetch_sub(1, Ordering::SeqCst);
    });
    let mut turn = SITES.lock().await;
    let sites = match &*turn {
        Some(sites) => Arc::clone(sites),
        None => {
            let sites = Arc::new([site(SIZES[0]).await, site(SIZES[1]).await]);
            defer_cleanup(move || async move {
                loop {
                    let mut turn = SITES.lock().await;
                    if USERS.load(Ordering::SeqCst) == 1 {
                        *turn = None;
                        *removal.lock().unwrap() = Some(turn);
                        break;
                    }
                    drop(turn);
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            });
            *turn = Some(Arc::clone(&sites));
            sites
        }
    };
    common::hold_until_cleanup(turn);
    sites
}

fn visitor() -> UserContext {
    let mut user = UserContext::anonymous();
    user.permissions.push("access content".to_string());
    user
}

/// Every link of `tree`, depth first.
fn flat(tree: &[MenuTreeLink]) -> Vec<(String, String)> {
    tree.iter()
        .flat_map(|link| {
            let own = (link.title.clone(), link.path.clone());
            std::iter::once(own).chain(flat(&link.children))
        })
        .collect()
}

impl Site {
    /// The menus of a page in `language` on a server that has read nothing.
    async fn menus(
        &self,
        language: &str,
        viewer: &UserContext,
    ) -> (Vec<Vec<(String, String)>>, Vec<String>) {
        let state = &host_app().state;
        state.clear_local_caches().await;
        let (menus, ran) = self
            .own
            .within(statements_of(site_menus(state, viewer, language, "/none")))
            .await;
        let drawn = ["main", "docs"].map(|menu| flat(&menus.menus_by_name[menu]));
        (drawn.to_vec(), ran)
    }

    /// The first `count` cards of the `docs` menu, on a server that has read
    /// the menus and nothing else.
    async fn docs_cards(&self, language: &str, count: usize) -> (usize, Vec<String>) {
        let state = &host_app().state;
        state.clear_local_caches().await;
        self.own
            .within(async {
                let menus = site_menus(state, &visitor(), language, "/none").await;
                let top: Vec<CardLink<'_>> = menus.menus_by_name["docs"]
                    .iter()
                    .take(count)
                    .map(|link| CardLink {
                        title: &link.title,
                        path: &link.path,
                    })
                    .collect();
                let (cards, ran) = statements_of(cards(state, &visitor(), language, &top)).await;
                let told = cards.iter().filter(|card| card.summary.is_some()).count();
                (told, ran)
            })
            .await
    }

    /// Sign the site's owner in and return their cookies.
    async fn sign_in(&self) -> String {
        const PASSWORD: &str = "test-password-123";
        let app = host_app();
        trovato_kernel::models::User::update_password(&app.db, self.owner, PASSWORD)
            .await
            .expect("set the owner's password");
        let signed_in = app
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, &self.own.host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", common::test_ip_for(&self.own.host))
                    .body(axum::body::Body::from(
                        json!({ "username": "owner", "password": PASSWORD }).to_string(),
                    ))
                    .expect("a request"),
            )
            .await;
        assert_eq!(signed_in.status(), StatusCode::OK, "sign the owner in");
        extract_cookies(&signed_in)
    }

    /// The statements of the screen at `path`, on a server that has read
    /// nothing, and what it shows.
    async fn screen(&self, cookies: &str, path: &str) -> (String, Vec<String>) {
        let app = host_app();
        app.state.clear_local_caches().await;
        let (response, ran) =
            statements_of(app.request_with_cookies(self.own.get(path), cookies)).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let bytes = to_bytes(response.into_body(), 64 * 1024 * 1024)
            .await
            .expect("read the page");
        (String::from_utf8_lossy(&bytes).into_owned(), ran)
    }
}

// =============================================================================
// Tests
// =============================================================================

/// Two menus are read by one statement for their links, one for the addresses
/// and, in another language, one for the pages' titles, whatever they hold.
#[test]
fn menus_of_a_thousand_links_cost_what_menus_of_three_do() {
    run_test(async {
        let sites = sites().await;
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        for (language, statements) in [("en", 2), ("it", 3)] {
            for viewer in [visitor(), admin.clone()] {
                let mut runs = Vec::new();
                for (site, count) in sites.iter().zip(SIZES) {
                    // Once uncounted, so what a server reads once in its life is
                    // read.
                    site.menus(language, &viewer).await;
                    let (drawn, ran) = site.menus(language, &viewer).await;
                    for menu in &drawn {
                        assert_eq!(menu.len(), count, "{language}");
                    }
                    let prefix = if language == "it" { "IT " } else { "" };
                    assert_eq!(drawn[0][0].0, format!("{prefix}Link 0"), "{language}");
                    runs.push(ran);
                }
                assert_eq!(runs[0].len(), statements, "{language}: {:?}", runs[0]);
                assert_eq!(runs[0], runs[1], "{language}");
            }
        }
    });
}

/// The cards of a docs menu read every page its top level leads to in one
/// statement, and the pages drawn in as many as three take.
#[test]
fn docs_cards_of_a_large_menu_cost_what_a_small_ones_do() {
    run_test(async {
        let sites = sites().await;
        for language in ["en", "it"] {
            let mut runs = Vec::new();
            for (site, count) in sites.iter().zip(SIZES) {
                site.docs_cards(language, count).await;
                let (told, ran) = site.docs_cards(language, count).await;
                // The top links to a page: every tenth, and of those two in four.
                assert_eq!(told, count.div_ceil(10).div_ceil(2), "{language}");
                runs.push(ran);
            }
            assert_eq!(runs[0].len(), DOCS_CARDS, "{language}: {:#?}", runs[0]);
            assert_eq!(runs[0], runs[1], "{language}");
        }
    });
}

/// What the cards of a docs menu cost a server that holds its menus and none of
/// its pages.
const DOCS_CARDS: usize = 2;

/// The menu screens and the item form's menu settings read a site's links in
/// as many statements whatever its menus hold.
#[test]
fn the_screens_of_a_large_menu_cost_what_a_small_ones_do() {
    run_test(async {
        let mut costs: Vec<Vec<(&str, Vec<String>)>> = Vec::new();
        for site in sites().await.iter() {
            let cookies = site.sign_in().await;
            let form = format!("/item/{}/edit", site.page);
            let mut screens = Vec::new();
            for (name, path, shows) in [
                ("menus", "/admin/structure/menus", "Main"),
                ("menu", "/admin/structure/menus/main", "Link 2"),
                ("add a link", "/admin/structure/menus/main/add", "Link 2"),
                ("item form", form.as_str(), "menu_enabled"),
            ] {
                site.screen(&cookies, path).await;
                let (html, ran) = site.screen(&cookies, path).await;
                assert!(html.contains(shows), "{name}: no {shows}: {html}");
                screens.push((name, ran));
            }
            costs.push(screens);
        }
        for ((name, small), (_, large)) in costs[0].iter().zip(&costs[1]) {
            // What a review compares (`--nocapture`).
            println!("{name}: {} statements", small.len());
            assert_eq!(small, large, "{name}");
        }
    });
}
