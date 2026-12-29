#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B257: search narrows by content type, sorts, and a plugin can search.
//!
//! Layers covered here:
//!
//! - the backend (`SearchService::search_filtered`): type filter, id
//!   restriction and every sort, with totals counted in the same `WHERE`;
//! - the routes: `/api/v1/search` and `/search` take `type` (repeated or a
//!   comma list) and `sort`, ignore what they do not know, and keep every
//!   parameter in pager links; the HTML form is labelled and keeps its values;
//! - the `search-items` host call, through WAT probes against the real
//!   linker: the acting user's access, the id cap, and agreement with the
//!   search page.
//!
//! Requires Postgres and Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, user_holding};
use serde_json::{Value, json};
use std::sync::Arc;
use trovato_kernel::host;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginInfo, PluginState};
use trovato_kernel::search::{SearchFilter, SearchSort};
use trovato_kernel::tap::{RequestState, UserContext};
use trovato_sdk::host_errors;
use uuid::Uuid;
use wasmtime::{Engine, Linker, Module, Store};

/// The second content type of the test that owns `term`, so a filter has
/// something to tell apart. Each test has its own, so one test's cleanup
/// never removes the type another is still using.
fn site_of(term: &str) -> String {
    format!("b257b{}", &term[term.len() - 12..])
}

async fn ensure_type(app: &TestApp, name: &str) {
    app.cleanup_content_type_on_exit(name);
    app.state
        .content_types()
        .replace(name, "Field Notes", None, json!({"fields": []}))
        .await
        .expect("create the second content type");
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn unique_term(prefix: &str) -> String {
    let id = Uuid::now_v7().simple().to_string();
    format!("{prefix}{}", &id[id.len() - 12..])
}

/// An item of `item_type` titled `"{term} {suffix}"`, deleted at the end.
async fn item(app: &TestApp, item_type: &str, term: &str, suffix: &str, status: i16) -> Uuid {
    if item_type != "page" {
        ensure_type(app, item_type).await;
    }
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: format!("{term} {suffix}"),
                author_id: Uuid::nil(),
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: None,
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("b257 search filter test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create")
        .id;
    let items = Arc::clone(app.state.items());
    defer_cleanup(move || async move {
        let _ = items.delete(id, &admin()).await;
    });
    id
}

/// Two pages and three sites matching `term`, created in this order (page
/// "b", page "d", site "a", site "c", site "e"); returns (pages, sites).
async fn fixture(app: &TestApp, term: &str) -> (Vec<Uuid>, Vec<Uuid>) {
    let mut pages = Vec::new();
    let mut sites = Vec::new();
    pages.push(item(app, "page", term, "b", 1).await);
    pages.push(item(app, "page", term, "d", 1).await);
    sites.push(item(app, &site_of(term), term, "a", 1).await);
    sites.push(item(app, &site_of(term), term, "c", 1).await);
    sites.push(item(app, &site_of(term), term, "e", 1).await);
    (pages, sites)
}

async fn get(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn api(app: &TestApp, query: &str, cookies: &str) -> (u64, Vec<String>) {
    let (status, body) = get(app, &format!("/api/v1/search?{query}"), cookies).await;
    assert_eq!(status, StatusCode::OK, "{query}: {body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    let ids = json["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    (json["total"].as_u64().unwrap(), ids)
}

async fn searcher(app: &TestApp, prefix: &str) -> String {
    user_holding(app, prefix, &["search content", "access content"])
        .await
        .1
}

fn strings(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(Uuid::to_string).collect()
}

// =============================================================================
// Backend
// =============================================================================

async fn backend(
    app: &TestApp,
    term: &str,
    filter: &SearchFilter,
    limit: i64,
    offset: i64,
) -> (i64, Vec<Uuid>) {
    let visibility = app
        .state
        .items()
        .search_visibility(&admin(), &[LIVE_STAGE_ID])
        .await;
    let found = app
        .state
        .search()
        .search_unrecorded_filtered(term, &visibility, filter, limit, offset)
        .await
        .expect("search");
    (found.total, found.results.iter().map(|r| r.id).collect())
}

/// The reproduction of the report: the same search with and without a type
/// filter counts differently, and the sorts put different items first.
#[test]
fn backend_type_filter_and_sorts_change_the_answer() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257be");
        let (pages, sites) = fixture(app, &term).await;

        let all = SearchFilter::default();
        assert_eq!(backend(app, &term, &all, 50, 0).await.0, 5);

        let only_sites = SearchFilter {
            types: vec![site_of(&term)],
            ..Default::default()
        };
        let (total, ids) = backend(app, &term, &only_sites, 50, 0).await;
        assert_eq!(total, 3, "the total counts only the filtered type");
        assert!(ids.iter().all(|id| sites.contains(id)));

        let both = SearchFilter {
            types: vec![site_of(&term), "page".to_string()],
            ..Default::default()
        };
        assert_eq!(backend(app, &term, &both, 50, 0).await.0, 5);

        let sorted = |sort| SearchFilter {
            sort,
            ..Default::default()
        };
        let (_, newest) = backend(app, &term, &sorted(SearchSort::Newest), 50, 0).await;
        let (_, oldest) = backend(app, &term, &sorted(SearchSort::Oldest), 50, 0).await;
        assert_eq!(newest.first(), Some(&sites[2]), "newest first");
        assert_eq!(oldest.first(), Some(&pages[0]), "oldest first");
        let mut reversed = oldest.clone();
        reversed.reverse();
        assert_eq!(newest, reversed, "oldest is newest backwards");

        // Title order: a (site), b (page), c (site), d (page), e (site).
        let (_, by_title) = backend(app, &term, &sorted(SearchSort::Title), 50, 0).await;
        assert_eq!(
            by_title,
            vec![sites[0], pages[0], sites[1], pages[1], sites[2]]
        );

        // Paging is stable: the pages of a sort join into the whole order.
        let mut joined = Vec::new();
        for offset in [0, 2, 4] {
            let (total, page) = backend(app, &term, &sorted(SearchSort::Title), 2, offset).await;
            assert_eq!(total, 5);
            joined.extend(page);
        }
        assert_eq!(joined, by_title);
    });
}

#[test]
fn backend_id_restriction_narrows_and_empty_matches_nothing() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257ids");
        let (pages, sites) = fixture(app, &term).await;

        let restricted = SearchFilter {
            item_ids: Some(vec![pages[0], sites[1], Uuid::now_v7()]),
            ..Default::default()
        };
        let (total, ids) = backend(app, &term, &restricted, 50, 0).await;
        assert_eq!(total, 2, "an id that is no item adds nothing");
        assert!(ids.contains(&pages[0]) && ids.contains(&sites[1]));

        let with_type = SearchFilter {
            types: vec![site_of(&term)],
            item_ids: Some(vec![pages[0], sites[1]]),
            ..Default::default()
        };
        assert_eq!(
            backend(app, &term, &with_type, 50, 0).await,
            (1, vec![sites[1]])
        );

        let none = SearchFilter {
            item_ids: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(backend(app, &term, &none, 50, 0).await.0, 0);
    });
}

/// A filter only narrows: an unpublished item stays out of the total whatever
/// is asked for, even when named by id.
#[test]
fn backend_filter_cannot_widen_access() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257acc");
        let draft = item(app, &site_of(&term), &term, "draft", 0).await;
        let live = item(app, &site_of(&term), &term, "live", 1).await;
        let visibility = app
            .state
            .items()
            .search_visibility(
                &viewer(&["search content", "access content"]),
                &[LIVE_STAGE_ID],
            )
            .await;
        let filter = SearchFilter {
            types: vec![site_of(&term)],
            item_ids: Some(vec![draft, live]),
            ..Default::default()
        };
        let found = app
            .state
            .search()
            .search_unrecorded_filtered(&term, &visibility, &filter, 50, 0)
            .await
            .unwrap();
        assert_eq!(found.total, 1);
        assert_eq!(found.results[0].id, live);
    });
}

/// A type a site owns narrows a search on that site's own host, is unknown on
/// the network's and on another site's, and a filter of such types alone never
/// becomes an empty list, which would mean every type.
#[test]
fn a_sites_own_type_is_a_type_to_search_there() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("bg172{}", &unique_term("")[..12]);
        let (own, other) = (Uuid::now_v7(), Uuid::now_v7());
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM site_item_type WHERE tenant_id = ANY($1)",
                "DELETE FROM tenant WHERE id = ANY($1)",
            ] {
                let _ = sqlx::query(sql).bind(vec![own, other]).execute(&db).await;
            }
        });
        for id in [own, other] {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(format!("bg172_{}", id.simple()))
                .execute(&app.db)
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, settings) \
             VALUES ($1, $2, 'Field notes', '{}')",
        )
        .bind(own)
        .bind(&name)
        .execute(&app.db)
        .await
        .unwrap();

        let asked = vec![name.clone(), "page".to_string()];
        let on = |tenant: Uuid| trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        };
        let search = app.state.search();
        let there = trovato_kernel::tenant_scope::scope(on(own), search.known_types(&asked))
            .await
            .unwrap();
        assert_eq!(there, asked);
        let elsewhere = trovato_kernel::tenant_scope::scope(on(other), search.known_types(&asked))
            .await
            .unwrap();
        assert_eq!(elsewhere, vec!["page".to_string()]);
        let network = search.known_types(&asked).await.unwrap();
        assert_eq!(network, vec!["page".to_string()]);
    });
}

/// A valid type is found wherever it stands in a long list of unknown names,
/// and the types a form offers are the ones the viewer finds items of.
#[test]
fn backend_type_list_and_offered_types() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257typ");
        let site = site_of(&term);
        fixture(app, &term).await;

        let mut asked: Vec<String> = (0..80).map(|n| format!("nosuchtype{n}")).collect();
        asked.push("page".to_string());
        asked.push("page".to_string());
        asked.push(site.clone());
        let known = app.state.search().known_types(&asked).await.unwrap();
        assert_eq!(known, vec!["page".to_string(), site.clone()]);

        // A type with only an unpublished item is offered to the one who may
        // see it and not to a visitor who may not.
        let drafts = format!("{}d", site_of(&term));
        let draft_term = unique_term("zqb257drf");
        item(app, &drafts, &draft_term, "mine", 0).await;
        let visitor = app
            .state
            .items()
            .search_visibility(
                &viewer(&["search content", "access content"]),
                &[LIVE_STAGE_ID],
            )
            .await;
        let offered = app
            .state
            .search()
            .filterable_types(&draft_term, &visitor)
            .await
            .unwrap();
        assert!(offered.is_empty(), "{offered:?}");
        let admin_visibility = app
            .state
            .items()
            .search_visibility(&admin(), &[LIVE_STAGE_ID])
            .await;
        let offered = app
            .state
            .search()
            .filterable_types(&draft_term, &admin_visibility)
            .await
            .unwrap();
        assert_eq!(offered, vec![drafts]);
        // Only the types of the matches, and none for an empty query.
        let offered = app
            .state
            .search()
            .filterable_types(&term, &admin_visibility)
            .await
            .unwrap();
        assert_eq!(offered, vec![site, "page".to_string()]);
        assert!(
            app.state
                .search()
                .filterable_types("  ", &admin_visibility)
                .await
                .unwrap()
                .is_empty()
        );
    });
}

// =============================================================================
// Routes
// =============================================================================

#[test]
fn json_type_and_sort_parameters() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257json");
        let site = site_of(&term);
        let (pages, sites) = fixture(app, &term).await;
        let cookies = searcher(app, "b257json").await;

        let (total, _) = api(app, &format!("q={term}"), &cookies).await;
        assert_eq!(total, 5);
        let (total, ids) = api(app, &format!("q={term}&type={site}"), &cookies).await;
        assert_eq!(total, 3, "a type filter changes the count");
        assert!(ids.iter().all(|id| strings(&sites).contains(id)));

        // Repeated, comma list, and both.
        let (total, _) = api(app, &format!("q={term}&type={site}&type=page"), &cookies).await;
        assert_eq!(total, 5);
        let (total, _) = api(app, &format!("q={term}&type={site},page"), &cookies).await;
        assert_eq!(total, 5);
        let (total, _) = api(
            app,
            &format!("q={term}&type=page&type={site},page"),
            &cookies,
        )
        .await;
        assert_eq!(total, 5);

        // An unknown type is ignored, not an error and not an empty page.
        let (total, _) = api(app, &format!("q={term}&type=nosuchtype"), &cookies).await;
        assert_eq!(total, 5);
        let (total, _) = api(app, &format!("q={term}&type={site},nosuchtype"), &cookies).await;
        assert_eq!(total, 3);

        let (_, newest) = api(app, &format!("q={term}&sort=newest&per_page=50"), &cookies).await;
        let (_, oldest) = api(app, &format!("q={term}&sort=oldest&per_page=50"), &cookies).await;
        assert_eq!(newest.first(), Some(&sites[2].to_string()));
        assert_eq!(oldest.first(), Some(&pages[0].to_string()));
        assert_ne!(newest.first(), oldest.first());

        // Anything else is relevance, the default.
        let (_, default) = api(app, &format!("q={term}&per_page=50"), &cookies).await;
        let (_, bogus) = api(app, &format!("q={term}&sort=bogus&per_page=50"), &cookies).await;
        assert_eq!(default, bogus);

        // A page walk of a sort never repeats or skips a row.
        let mut walked = Vec::new();
        for page in 1..=3 {
            let (total, ids) = api(
                app,
                &format!("q={term}&sort=title&per_page=2&page={page}"),
                &cookies,
            )
            .await;
            assert_eq!(total, 5);
            walked.extend(ids);
        }
        assert_eq!(
            walked,
            strings(&[sites[0], pages[0], sites[1], pages[1], sites[2]])
        );
    });
}

/// The HTML page: a labelled GET form that keeps its values, pager links that
/// keep every parameter, and a type filter limited to what the visitor finds.
#[test]
fn html_form_and_pager_keep_parameters() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257html");
        let site = site_of(&term);
        fixture(app, &term).await;
        let cookies = searcher(app, "b257html").await;

        let (status, html) = get(
            app,
            &format!("/search?q={term}&type={site}&sort=title&limit=2"),
            &cookies,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Found 3 results"), "{html}");

        // Accessible, JavaScript free GET form.
        assert!(html.contains("<form class=\"search-filters\" method=\"get\""));
        assert!(html.contains("<fieldset class=\"search-filter-types\">"));
        assert!(html.contains("<legend>Content type</legend>"));
        assert!(html.contains("<label for=\"search-sort\">Sort by</label>"));
        assert!(html.contains("<select id=\"search-sort\" name=\"sort\">"));
        assert!(html.contains(&format!(
            "<input type=\"hidden\" name=\"q\" value=\"{term}\">"
        )));
        // Every checkbox has its label.
        for name in [site_of(&term).as_str(), "page"] {
            assert!(
                html.contains(&format!("id=\"search-type-{name}\"")),
                "{name} is offered"
            );
            assert!(html.contains(&format!("<label for=\"search-type-{name}\">")));
        }
        // Current values are kept.
        let blog_box = html
            .find(&format!("id=\"search-type-{}\"", site_of(&term)))
            .unwrap();
        assert!(html[blog_box..blog_box + 120].contains("checked"));
        let page_box = html.find("id=\"search-type-page\"").unwrap();
        assert!(!html[page_box..page_box + 120].contains("checked"));
        assert!(html.contains("<option value=\"title\" selected>"));
        // A type nobody can find is not offered.
        assert!(!html.contains("id=\"search-type-nosuchtype\""));

        // The pager keeps q, type, sort and limit.
        assert!(
            html.contains(&format!(
                "/search?q={term}&amp;type={site}&amp;sort=title&amp;limit=2&amp;page=2"
            )),
            "{html}"
        );

        // Editing the query keeps the filter, the sort and the page size: the
        // search box carries them as hidden fields.
        for (name, value) in [("type", site.as_str()), ("sort", "title"), ("limit", "2")] {
            let tag = html
                .match_indices("<input")
                .map(|(i, _)| &html[i..i + html[i..].find('>').unwrap()])
                .find(|t| t.contains("hidden") && t.contains(&format!("name=\"{name}\"")));
            let tag = tag.unwrap_or_else(|| panic!("no hidden {name} in the search form"));
            assert!(tag.contains(&format!("value=\"{value}\"")), "{tag}");
        }

        // Every pair of the request but `page` rides along, an explicit
        // default sort and a parameter the kernel does not know included.
        let (_, html) = get(
            app,
            &format!("/search?q={term}&sort=relevance&limit=2&utm=x&page=1"),
            &cookies,
        )
        .await;
        assert!(
            html.contains(&format!(
                "/search?q={term}&amp;sort=relevance&amp;limit=2&amp;utm=x&amp;page=2"
            )),
            "{html}"
        );

        // An unknown type does not break the page.
        let (status, html) = get(app, &format!("/search?q={term}&type=zzz"), &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Found 5 results"));
    });
}

/// The old URLs keep working.
#[test]
fn plain_query_and_paging_urls_are_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257plain");
        fixture(app, &term).await;
        let cookies = searcher(app, "b257plain").await;
        let (status, html) = get(app, &format!("/search?q={term}&limit=2"), &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&format!("/search?q={term}&amp;limit=2&amp;page=2")));
        assert!(
            !html.contains("sort="),
            "default sort adds nothing to links"
        );
    });
}

// =============================================================================
// Host call
// =============================================================================

fn wat_bytes(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn probe(arg: &str) -> String {
    format!(
        r#"
(module
  (import "trovato:kernel/item-api" "search-items" (func $f (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 600)
  (data (i32.const 0) "{}")
  (func (export "run") (result i32)
    (call $f (i32.const 0) (i32.const {}) (i32.const 1048576) (i32.const 262144))))
"#,
        wat_bytes(arg),
        arg.len()
    )
}

struct Answer {
    code: i32,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        assert!(
            self.code > 0,
            "expected output, got host code {}",
            self.code
        );
        serde_json::from_str(&self.body).unwrap()
    }
    fn ids(&self) -> Vec<String> {
        self.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect()
    }
}

async fn search_items(app: &TestApp, request: &Value, user: UserContext, bg: bool) -> Answer {
    let manifest = "name = \"search_probe\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
                    [capabilities]\nhost_interfaces = [\"item-api\"]\n";
    let info = PluginInfo::parse_str(manifest, std::path::Path::new("search_probe.info.toml"))
        .expect("manifest");
    let policy = DbPolicy::derive(&info, std::path::Path::new("."));
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, probe(&request.to_string())).expect("compile");
    let state = PluginState::with_db_policy(
        RequestState::new(user, app.state.tap_services().clone()),
        "search_probe".to_string(),
        Arc::new(policy),
        ResourceLimits::default(),
    )
    .with_item_background(bg);
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("instantiate");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();
    let code = run.call_async(&mut store, ()).await.expect("run");
    let body = if code > 0 {
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        let mut buf = vec![0u8; code as usize];
        memory.read(&store, 1048576, &mut buf).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    } else {
        String::new()
    };
    Answer { code, body }
}

fn viewer(perms: &[&str]) -> UserContext {
    UserContext::authenticated(
        Uuid::now_v7(),
        perms.iter().map(|p| (*p).to_string()).collect(),
    )
}

#[test]
fn host_search_filters_sorts_and_restricts() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257host");
        let (pages, sites) = fixture(app, &term).await;
        let user = || viewer(&["search content", "access content"]);

        let all = search_items(app, &json!({"query": term, "limit": 50}), user(), false).await;
        assert_eq!(all.json()["total"], 5);
        let first = &all.json()["items"][0];
        assert!(first["title"].as_str().unwrap().starts_with(&term));
        assert!(first["type"].is_string());
        assert!(first.get("excerpt").is_some());

        let sites_only = search_items(
            app,
            &json!({"query": term, "types": [site_of(&term), "nosuchtype"], "sort": "title"}),
            user(),
            false,
        )
        .await;
        assert_eq!(sites_only.json()["total"], 3);
        assert_eq!(sites_only.ids(), strings(&sites));

        let newest = search_items(
            app,
            &json!({"query": term, "sort": "newest", "limit": 1, "offset": 1}),
            user(),
            false,
        )
        .await;
        assert_eq!(newest.json()["total"], 5, "the total ignores the page");
        assert_eq!(newest.ids(), strings(&[sites[1]]));

        // A plugin's grouping: only these items.
        let group = search_items(
            app,
            &json!({"query": term, "item_ids": [pages[1], sites[0]], "sort": "oldest"}),
            user(),
            false,
        )
        .await;
        assert_eq!(group.json()["total"], 2);
        assert_eq!(group.ids(), strings(&[pages[1], sites[0]]));
    });
}

/// An item the acting user may not see is not returned, not counted, and
/// naming it in `item_ids` changes nothing; the answer is what `/search`
/// gives the same user.
#[test]
fn host_search_never_shows_what_the_search_page_hides() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257priv");
        let live = item(app, &site_of(&term), &term, "live", 1).await;
        let draft = item(app, &site_of(&term), &term, "draft", 0).await;
        let user = viewer(&["search content", "access content"]);

        let answer = search_items(
            app,
            &json!({"query": term, "item_ids": [live, draft]}),
            user.clone(),
            false,
        )
        .await;
        assert_eq!(answer.json()["total"], 1, "the draft is not counted");
        assert_eq!(answer.ids(), strings(&[live]));

        // The same user on the search page.
        let cookies = searcher(app, "b257priv").await;
        let (total, ids) = api(app, &format!("q={term}"), &cookies).await;
        assert_eq!(total, 1);
        assert_eq!(ids, strings(&[live]));

        // An administrator sees both, as on the search page.
        let as_admin = search_items(
            app,
            &json!({"query": term}),
            UserContext::administrator(Uuid::now_v7(), vec![]),
            false,
        )
        .await;
        assert_eq!(as_admin.json()["total"], 2);
        let _ = draft;
    });
}

#[test]
fn host_search_needs_the_search_permissions() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257perm");
        item(app, &site_of(&term), &term, "live", 1).await;
        for perms in [&[][..], &["search content"][..], &["access content"][..]] {
            let answer = search_items(app, &json!({"query": term}), viewer(perms), false).await;
            assert_eq!(
                answer.code,
                host_errors::ERR_ITEM_ACCESS_DENIED,
                "holding {perms:?}"
            );
        }
        let anonymous = search_items(
            app,
            &json!({"query": term}),
            UserContext::anonymous(),
            false,
        )
        .await;
        assert_eq!(anonymous.code, host_errors::ERR_ITEM_ACCESS_DENIED);
    });
}

#[test]
fn host_search_refuses_too_many_ids_and_caps_the_limit() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257cap");
        let (_, _) = fixture(app, &term).await;
        let user = || viewer(&["search content", "access content"]);

        let ids = |n: usize| {
            (0..n)
                .map(|_| Uuid::now_v7().to_string())
                .collect::<Vec<_>>()
        };
        let over = search_items(
            app,
            &json!({"query": term, "item_ids": ids(10_001)}),
            user(),
            false,
        )
        .await;
        assert_eq!(over.code, host_errors::ERR_ITEM_SEARCH_IDS_TOO_MANY);
        let at_cap = search_items(
            app,
            &json!({"query": term, "item_ids": ids(10_000)}),
            user(),
            false,
        )
        .await;
        assert_eq!(at_cap.json()["total"], 0);

        let malformed = search_items(app, &json!({"nope": 1}), user(), false).await;
        assert_eq!(malformed.code, host_errors::ERR_PARAM_DESERIALIZE);

        // A limit above 50 is cut to 50, not refused: with more than 50
        // matches, exactly 50 come back and the total still counts them all.
        for n in 0..51 {
            item(app, "page", &term, &format!("extra{n}"), 1).await;
        }
        let big = search_items(app, &json!({"query": term, "limit": 5000}), user(), false).await;
        assert_eq!(big.json()["items"].as_array().unwrap().len(), 50);
        assert_eq!(big.json()["total"], 56);
    });
}

/// From cron or a queue worker the call needs `item_background`.
#[test]
fn host_search_background_needs_the_capability() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqb257bg");
        item(app, &site_of(&term), &term, "live", 1).await;
        let denied = search_items(
            app,
            &json!({"query": term}),
            common::system_context(&app.db).await,
            false,
        )
        .await;
        assert_eq!(denied.code, host_errors::ERR_ITEM_BACKGROUND_DENIED);
        let allowed = search_items(
            app,
            &json!({"query": term}),
            common::system_context(&app.db).await,
            true,
        )
        .await;
        assert_eq!(allowed.json()["total"], 1);
    });
}
