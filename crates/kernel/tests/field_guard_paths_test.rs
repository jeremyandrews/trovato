#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663, path by path: while an enabled plugin that guards fields is missing,
//! no field of any item leaves the site through a page, a feed, a gather, a
//! search, an index, an AI prompt, an export or a tool, and saving an item
//! keeps what its author could not see.
//!
//! The control of each path is the same site with the plugin whole, where the
//! unguarded field is there and the guarded one is not: a path that shows
//! neither would prove nothing. Requires Postgres and Redis.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use field_guard_site::{OPEN, PRIVATE, PUBLIC, SECRET, Site, TYPE};
use field_guard_site::{admin, get, make_item, make_note, member, visitor};
use serde_json::{Value, json};
use trovato_kernel::gather::types::GatherQuery;
use trovato_kernel::models::{Item, UpdateItem};
use trovato_kernel::routes::api_search::{ResultRef, build_results_context};
use trovato_kernel::search::SearchSettings;
use trovato_kernel::services::ai_chat::ChatConfig;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Break the guard's module, as a bad copy of a release does.
fn break_guard(site: &Site) {
    std::fs::write(site.guard_file("wasm"), "not a module").unwrap();
}

/// A gather of the notes, its title and both fields in each row, with a feed.
async fn gather(app: &TestApp, id: &str, more: Value) {
    let mut definition = json!({
        "base_table": "item",
        "item_type": TYPE,
        "fields": [
            { "field_name": "title" },
            { "field_name": format!("fields.{PRIVATE}"), "label": "Private" },
            { "field_name": format!("fields.{PUBLIC}"), "label": "Public" },
            { "field_name": "fields" },
            { "field_name": "id" },
        ],
        "stage_aware": true,
    });
    for (key, value) in more.as_object().unwrap() {
        definition[key] = value.clone();
    }
    let mut query: GatherQuery = serde_json::from_value(json!({
        "query_id": id,
        "label": id,
        "definition": definition,
        "display": { "items_per_page": 10 },
        "plugin": "core",
        "created": 0,
        "changed": 0,
    }))
    .unwrap();
    query.display.feed = Some(
        serde_json::from_value(
            json!({ "path": format!("/{id}.xml"), "items": 20, "full_content": true }),
        )
        .unwrap(),
    );
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register the gather");
}

/// The body of a page, which must be `200`.
async fn page(app: &TestApp, path: &str, cookies: &str) -> String {
    let (status, body) = get(app, path, cookies).await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

fn holds_no_field(what: &str, text: &str) {
    assert!(
        !text.contains(SECRET),
        "{what} gives the private value: {text}"
    );
    assert!(!text.contains(OPEN), "{what} gives a field: {text}");
}

/// Every page and answer a visitor can ask for, and what a member's token,
/// an AI prompt and the export read.
async fn everything_read(app: &TestApp, note: Uuid) -> Vec<(String, String)> {
    let mut read = Vec::new();
    for path in [
        format!("/item/{note}"),
        format!("/api/v1/item/{note}"),
        format!("/api/v1/items?type={TYPE}"),
        "/gather/guarded_list".to_string(),
        "/api/v1/query/guarded_list/execute".to_string(),
        "/guarded_list.xml".to_string(),
        "/guarded_list.atom".to_string(),
        "/search?q=Findable".to_string(),
        "/api/v1/search?q=Findable".to_string(),
        "/".to_string(),
    ] {
        let body = page(app, &path, "").await;
        read.push((path, body));
    }
    let cookies = member_cookies(app).await;
    for path in [
        format!("/item/{note}"),
        format!("/item/{note}/revisions"),
        "/api/v1/query/guarded_list/execute".to_string(),
        "/search?q=Findable".to_string(),
        format!("/item/{note}/edit"),
    ] {
        let body = page(app, &path, &cookies).await;
        read.push((format!("a member's {path}"), body));
    }
    let items = app.state.items();
    for (who, user) in [("visitor", visitor()), ("member", member())] {
        let chat = ChatConfig::default();
        let context = app
            .state
            .ai_chat()
            .search_for_context("Findable", &chat, &user, items)
            .await;
        read.push((format!("the chat context of a {who}"), context));
        let results = [ResultRef {
            url: format!("/item/{note}"),
        }];
        let context =
            build_results_context(&app.db, items, &user, &SearchSettings::default(), &results)
                .await
                .unwrap();
        assert!(
            context.contains("Findable"),
            "the title is there: {context}"
        );
        read.push((format!("the search summary context of a {who}"), context));
    }
    read
}

/// A member who may read content and edit any, signed in.
async fn member_cookies(app: &TestApp) -> String {
    let permissions = ["access content", "edit any content", "view revisions"];
    common::user_holding(app, "guarded", &permissions).await.1
}

/// Item pages and their JSON, lists, feeds, gathers, searches, the edit form and
/// the AI contexts.
#[test]
fn no_page_list_feed_search_or_prompt_gives_a_field() {
    run_test(async {
        let site = Site::guarded("b663_paths").await;
        let app = Box::pin(site.start()).await;
        for field in [PRIVATE, PUBLIC] {
            app.state
                .search()
                .configure_field(TYPE, field, 'B')
                .await
                .unwrap();
        }
        gather(&app, "guarded_list", json!({})).await;
        let note = make_note(&app, "Findable note").await;

        let mut shown = Vec::new();
        for (what, text) in Box::pin(everything_read(&app, note)).await {
            assert!(
                !text.contains(SECRET),
                "{what} gives the private value: {text}"
            );
            if text.contains(OPEN) {
                shown.push(what);
            }
        }
        // What shows the unguarded field with the guard whole.
        for path in ["/item/", "/api/v1/item/", "/api/v1/query/", ".xml", "/edit"] {
            assert!(
                shown.iter().any(|what| what.contains(path)),
                "the control: {path} shows the public note, among {shown:?}"
            );
        }
        assert!(
            shown.iter().any(|w| w.starts_with("the chat context")),
            "{shown:?}"
        );
        assert!(
            shown.iter().any(|w| w.starts_with("the search summary")),
            "{shown:?}"
        );
        // The guard is there and traps: each of these requests is closed, and
        // the first it answers again is not.
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        for (what, text) in Box::pin(everything_read(&app, note)).await {
            holds_no_field(&format!("while the guard traps, {what}"), &text);
        }
        for word in [OPEN, SECRET] {
            for path in [
                format!("/search?q={word}"),
                format!("/api/v1/search?q={word}"),
            ] {
                let found = page(&app, &path, "").await;
                assert!(!found.contains("Findable note"), "{path}: {found}");
                assert!(!found.contains("\"total\":1"), "{path}: {found}");
                assert!(!found.contains(TYPE), "{path} names its type: {found}");
            }
            let chat = ChatConfig::default();
            let context = app
                .state
                .ai_chat()
                .search_for_context(word, &chat, &visitor(), app.state.items())
                .await;
            assert!(!context.contains("Findable note"), "{word}: {context}");
        }
        for path in ["/search?q=Findable", "/api/v1/search?q=Findable"] {
            let found = page(&app, path, "").await;
            assert!(found.contains("Findable note"), "{path}: {found}");
        }
        site.guard_mode("ok").await;
        let whole = page(&app, &format!("/item/{note}"), "").await;
        assert!(whole.contains(OPEN) && !whole.contains(SECRET), "{whole}");

        // A word of the unguarded field finds the item, and none of the other.
        assert!(
            page(&app, &format!("/search?q={OPEN}"), "")
                .await
                .contains("Findable note")
        );

        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        for (what, text) in Box::pin(everything_read(&app, note)).await {
            holds_no_field(&what, &text);
        }
        for word in [OPEN, SECRET] {
            let found = page(&app, &format!("/search?q={word}"), "").await;
            assert!(!found.contains("Findable note"), "{word} finds it: {found}");
        }
        assert!(
            page(&app, "/search?q=Findable", "")
                .await
                .contains("Findable note"),
            "a title is still found"
        );
        // An excluded word leaves out what has it in the title, and says nothing
        // of what has it in a field.
        for (word, found) in [(OPEN, true), (SECRET, true), ("note", false)] {
            let page = page(&app, &format!("/search?q=Findable+-{word}"), "").await;
            assert_eq!(page.contains("Findable note"), found, "-{word}: {page}");
        }
    });
}

/// What search leaves out by its type stays out of a search of titles alone.
#[test]
fn a_search_of_titles_finds_no_type_search_leaves_out() {
    run_test(async {
        let site = Site::guarded("b663_types").await;
        site.add_type("left_out", json!({ "search": { "include": false } }))
            .await;
        site.add_type("without_page", json!({ "has_page": false }))
            .await;
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        make_note(&app, "Findable note").await;
        for item_type in ["left_out", "without_page"] {
            make_item(&app, item_type, &format!("Findable {item_type}")).await;
        }
        for query in ["Findable", "Findable+-absent"] {
            let found = page(&app, &format!("/api/v1/search?q={query}"), "").await;
            let found: Value = serde_json::from_str(&found).unwrap();
            let titles: Vec<&str> = found["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|hit| hit["title"].as_str().unwrap())
                .collect();
            assert_eq!(titles, ["Findable note"], "{query}: {found}");
        }
    });
}

/// The titles a stored gather gives a visitor, in its order.
async fn rows(app: &TestApp, path: &str) -> Vec<String> {
    let body = page(app, &format!("/api/v1/query/{path}"), "").await;
    let body: Value = serde_json::from_str(&body).unwrap();
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no rows in {body}"))
        .iter()
        .map(|row| row["title"].as_str().unwrap().to_string())
        .collect()
}

/// A gather that filters or sorts by a hidden field would tell its value row by
/// row.
#[test]
fn a_gather_neither_filters_nor_sorts_by_a_hidden_field() {
    run_test(async {
        let site = Site::guarded("b663_steer").await;
        let app = Box::pin(site.start()).await;
        let public = format!("fields.{PUBLIC}");
        let filter =
            json!([{ "field": public, "operator": "equals", "value": null, "exposed": true }]);
        gather(&app, "by_field", json!({ "filters": filter })).await;
        for (id, direction) in [("sorted_up", "asc"), ("sorted_down", "desc")] {
            let sorts = json!([{ "field": public, "direction": direction }]);
            gather(&app, id, json!({ "sorts": sorts })).await;
        }
        let first = make_note(&app, "First note").await;
        make_note(&app, "Second note").await;
        app.state
            .items()
            .update(
                first,
                serde_json::from_value(json!({ "fields": { PUBLIC: { "value": "Aardvark" } } }))
                    .unwrap(),
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();
        let filtered = format!("by_field/execute?{public}=Aardvark");
        assert_eq!(rows(&app, &filtered).await, ["First note"], "the control");
        let up = rows(&app, "sorted_up/execute").await;
        let down = rows(&app, "sorted_down/execute").await;
        assert_ne!(up, down, "the control");
        drop(app);

        break_guard(&site);
        let app = Box::pin(site.start()).await;
        assert_eq!(
            rows(&app, &filtered).await.len(),
            2,
            "the filter tells nothing"
        );
        assert_eq!(
            rows(&app, "sorted_up/execute").await,
            rows(&app, "sorted_down/execute").await,
            "neither does the order"
        );
    });
}

fn update(fields: Value) -> UpdateItem {
    serde_json::from_value(json!({ "title": "Renamed", "fields": fields })).unwrap()
}

/// Saving an item keeps every value its author could not see, and refuses a
/// change to one: with the title alone changed, with the fields left out, and on
/// a draft ahead of the published revision, whose own values are kept.
#[test]
fn a_save_keeps_what_its_author_cannot_see() {
    run_test(async {
        let site = Site::guarded("b663_saves").await;
        let app = Box::pin(site.start()).await;
        let note = make_note(&app, "A note").await;
        let drafted = make_note(&app, "Drafted").await;
        // One whose published revision has no field at all.
        let bare = make_note(&app, "Drafted from nothing").await;
        sqlx::query("UPDATE item SET fields = '{}' WHERE id = $1")
            .bind(bare)
            .execute(site.pool())
            .await
            .unwrap();
        // The notes are moderated from here on, and one has a draft ahead of what
        // is published.
        sqlx::query(
            "UPDATE item_type SET settings = settings || '{\"moderation\": true}' WHERE type = $1",
        )
        .bind(TYPE)
        .execute(site.pool())
        .await
        .unwrap();
        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        let draft =
            json!({ PRIVATE: { "value": "draft secret" }, PUBLIC: { "value": "draft open" } });
        for id in [drafted, bare] {
            app.state
                .items()
                .update_moderated(id, update(draft.clone()), Some("draft"), &admin())
                .await
                .expect("an administrator saves a draft");
        }
        let (writer, _) = common::user_holding(&app, "writer", &[]).await;
        let writer = UserContext::authenticated(
            writer,
            [
                "access content",
                "edit any content",
                "publish content",
                "use editorial transition create_new_draft",
                "use editorial transition publish",
            ]
            .map(str::to_string)
            .to_vec(),
        );
        let items = app.state.items();
        let before = Item::find_by_id(&app.db, note)
            .await
            .unwrap()
            .unwrap()
            .fields;

        for fields in [json!({}), before.clone()] {
            items
                .update_moderated(note, update(fields), Some("published"), &writer)
                .await
                .expect("a save that changes no hidden field");
            let after = Item::find_by_id(&app.db, note).await.unwrap().unwrap();
            assert_eq!(after.title, "Renamed");
            assert_eq!(after.fields, before, "every value is kept");
        }
        for field in [PRIVATE, PUBLIC] {
            for value in [json!({ "value": "guessed" }), Value::Null] {
                let refused = items
                    .update_moderated(
                        note,
                        update(json!({ field: value })),
                        Some("published"),
                        &writer,
                    )
                    .await
                    .expect_err("a change to a hidden field is refused");
                assert!(refused.to_string().contains(field), "{refused}");
            }
        }
        let after = Item::find_by_id(&app.db, note).await.unwrap().unwrap();
        assert_eq!(after.fields, before);

        // The draft: saved again as a draft, then published.
        for id in [drafted, bare] {
            for state in ["draft", "published"] {
                items
                    .update_moderated(id, update(json!({})), Some(state), &writer)
                    .await
                    .unwrap_or_else(|e| panic!("save the draft as {state}: {e:#}"));
                let latest = Item::latest_revision(&app.db, id).await.unwrap().unwrap();
                assert_eq!(latest.fields, draft, "the draft's values, saved as {state}");
            }
            let after = Item::find_by_id(&app.db, id).await.unwrap().unwrap();
            assert_eq!(after.fields, draft, "published with its own values");
        }
    });
}

/// The edit form shows no hidden field, says nothing of it, and a post of it
/// keeps what is stored.
#[test]
fn the_edit_form_and_its_save_keep_hidden_values() {
    run_test(async {
        let site = Site::guarded("b663_form").await;
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        let note = make_note(&app, "A note").await;
        let cookies = member_cookies(&app).await;
        let form = page(&app, &format!("/item/{note}/edit"), &cookies).await;
        holds_no_field("the edit form", &form);
        for name in [PRIVATE, PUBLIC] {
            assert!(!form.contains(&format!("name=\"{name}")), "{form}");
        }
        let (status, said) = submit_form(&app, note, &cookies, &[]).await;
        assert!(status.is_redirection(), "{status}: {said}");
        let after = Item::find_by_id(&app.db, note).await.unwrap().unwrap();
        assert_eq!(after.title, "Renamed");
        assert_eq!(after.fields[PRIVATE]["value"], SECRET);
        assert_eq!(after.fields[PUBLIC]["value"], OPEN);
    });
}

/// How often the server has looked a field decision up.
fn field_lookups(app: &TestApp) -> u64 {
    let text = app.state.metrics().encode();
    ["cache_hits_total", "cache_misses_total"]
        .iter()
        .map(|series| {
            let name = format!("{series}{{cache=\"field_access\"}} ");
            let line = text.lines().find_map(|line| line.strip_prefix(&name));
            line.expect("the series").parse::<u64>().unwrap()
        })
        .sum()
}

/// Who may change the menus changes the text and the address of a link while the
/// guard is missing: they are what every link has, no field a site added.
#[test]
fn a_menu_link_is_still_changed_by_who_may_change_the_menus() {
    run_test(async {
        let site = Site::guarded("bg15v_guard_link").await;
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        let link = trovato_kernel::models::MenuLink::create(
            &app.db,
            serde_json::from_value(json!({
                "menu_name": "main", "title": "Before", "path": "/before"
            }))
            .unwrap(),
        )
        .await
        .expect("make a link");
        // The permission of this host, and no role that holds every one.
        let keeper = ["access administration pages", "administer menus"];
        let cookies = common::user_holding(&app, "keeper", &keeper).await.1;
        let path = format!("/admin/structure/menus/main/{}/edit", link.id);
        let form = page(&app, &path, &cookies).await;
        let mut body = url::form_urlencoded::Serializer::new(String::new());
        for hidden in ["_token", "revision", "path_shown"] {
            let value = common::input_value_in(&form, hidden).unwrap_or_default();
            body.append_pair(hidden, &value);
        }
        body.append_pair(
            "_form_build_id",
            &common::form_build_id(&form, "menu_link_form"),
        )
        .append_pair("title", "After")
        .append_pair("path", "/after")
        .append_pair("weight", "9");
        let request = Request::post(&path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body.finish()))
            .unwrap();
        let answer = app.request_with_cookies(request, &cookies).await;
        assert_eq!(answer.status(), axum::http::StatusCode::SEE_OTHER);
        let after = Item::find_by_id(&app.db, link.id).await.unwrap().unwrap();
        assert_eq!(after.title, "After");
        assert_eq!(after.fields["link"], json!({ "uri": "/after" }));
        assert_eq!(after.fields["weight"], json!(9));
    });
}

/// Send the edit form of `note` as `cookies`' account gets it, retitled, with
/// `more` after it.
async fn submit_form(
    app: &TestApp,
    note: Uuid,
    cookies: &str,
    more: &[(&str, &str)],
) -> (axum::http::StatusCode, String) {
    let path = format!("/item/{note}/edit");
    let form = page(app, &path, cookies).await;
    let mut body = url::form_urlencoded::Serializer::new(String::new());
    for hidden in ["_token", "_form_build_id", "_form_id", "revision_id"] {
        let value = common::input_value_in(&form, hidden).unwrap_or_default();
        body.append_pair(hidden, &value);
    }
    body.append_pair("title", "Renamed")
        .append_pair("status", "1")
        .extend_pairs(more);
    let request = Request::post(&path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.finish()))
        .unwrap();
    let answer = app.request_with_cookies(request, cookies).await;
    let status = answer.status();
    let said = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&said).into_owned())
}

/// A preview is made over what the item stores, the values its author was not
/// shown included.
#[test]
fn a_preview_shows_no_hidden_field() {
    run_test(async {
        let site = Site::guarded("b663_preview").await;
        for broken in [false, true] {
            if broken {
                break_guard(&site);
            }
            let app = Box::pin(site.start()).await;
            let note = make_note(&app, "A note").await;
            let cookies = member_cookies(&app).await;
            let (status, shown) = submit_form(&app, note, &cookies, &[("preview", "1")]).await;
            assert_eq!(status, 200, "{shown}");
            assert!(shown.contains("Renamed"), "{shown}");
            assert!(!shown.contains(SECRET), "{shown}");
            // With the guard whole, what the form did not send is shown as stored.
            assert_eq!(shown.contains(OPEN), !broken, "{shown}");

            // The preview and the form under it are decided once: the page asks
            // no more than the same form shown again for an error does.
            let asked = async |more: &[(&str, &str)]| {
                let before = field_lookups(&app);
                submit_form(&app, note, &cookies, more).await;
                field_lookups(&app) - before
            };
            let refused = asked(&[("retention_days", "x"), ("title", "")]).await;
            let previewed = asked(&[("preview", "1")]).await;
            assert_eq!(previewed, refused, "broken: {broken}");
            assert_eq!(refused == 0, broken, "the control: {refused}");
        }
    });
}

/// What `trovato:kernel/item-api` gives a plugin acting for `user`.
async fn asked_by_a_plugin(app: &TestApp, user: UserContext, func: &str, input: &str) -> String {
    use trovato_kernel::plugin::{DbPolicy, PluginState, limits::ResourceLimits};
    use trovato_kernel::tap::{RequestServices, RequestState};
    let data: String = input.bytes().map(|b| format!("\\{b:02x}")).collect();
    let probe = format!(
        r#"(module
  (import "trovato:kernel/item-api" "{func}" (func $ask (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (data (i32.const 0) "{data}")
  (func (export "run") (result i32)
    (call $ask (i32.const 0) (i32.const {}) (i32.const 8192) (i32.const 65536))))"#,
        input.len()
    );
    let engine = wasmtime::Engine::default();
    let mut linker = wasmtime::Linker::new(&engine);
    trovato_kernel::host::register_all(&mut linker).unwrap();
    let module = wasmtime::Module::new(&engine, probe).unwrap();
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
    services.set_item_service(app.state.items());
    let state = PluginState::with_db_policy(
        RequestState::new(user, services),
        "asker".to_string(),
        std::sync::Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    );
    let mut store = wasmtime::Store::new(&engine, state);
    let asker = linker.instantiate_async(&mut store, &module).await.unwrap();
    let run = asker.get_typed_func::<(), i32>(&mut store, "run").unwrap();
    let wrote = run.call_async(&mut store, ()).await.unwrap();
    let wrote = usize::try_from(wrote).unwrap_or_else(|_| panic!("{func} answered {wrote}"));
    let mut answer = vec![0; wrote];
    let memory = asker.get_memory(&mut store, "memory").unwrap();
    memory.read(&store, 8192, &mut answer).unwrap();
    String::from_utf8(answer).unwrap()
}

/// Another plugin reads items for the account it acts for, so it is given what
/// that account may see.
#[test]
fn a_plugin_is_given_no_hidden_field() {
    run_test(async {
        let site = Site::guarded("b663_host").await;
        for broken in [false, true] {
            if broken {
                break_guard(&site);
            }
            let app = Box::pin(site.start()).await;
            let note = make_note(&app, "A note").await;
            let words = json!({ PRIVATE: { "value": SECRET }, PUBLIC: { "value": OPEN } });
            common::translate(&app.db, note, "it", "A note, translated", words).await;
            for (func, input) in [
                ("get-item", note.to_string()),
                ("query-items", json!({ "type": TYPE }).to_string()),
                ("list-translations", json!([note]).to_string()),
            ] {
                for user in [visitor(), member()] {
                    let given = asked_by_a_plugin(&app, user, func, &input).await;
                    assert!(given.contains("A note"), "{func}: {given}");
                    assert!(!given.contains(SECRET), "{func}: {given}");
                    assert_eq!(given.contains(OPEN), !broken, "{func}: {given}");
                }
            }
        }
    });
}

/// A translation is read and written by the same rule.
#[test]
fn a_translation_gives_no_field_and_keeps_its_own() {
    run_test(async {
        let site = Site::guarded("b663_words").await;
        let app = Box::pin(site.start()).await;
        let note = make_note(&app, "A note").await;
        let words = json!({ PRIVATE: { "value": SECRET }, PUBLIC: { "value": OPEN } });
        common::translate(&app.db, note, "it", "Una nota", words).await;
        let shown = page(&app, &format!("/it/item/{note}"), "").await;
        assert!(
            shown.contains("Una nota") && shown.contains(OPEN),
            "{shown}"
        );
        assert!(!shown.contains(SECRET), "{shown}");
        drop(app);

        break_guard(&site);
        let app = Box::pin(site.start()).await;
        let shown = page(&app, &format!("/it/item/{note}"), "").await;
        assert!(shown.contains("Una nota"), "{shown}");
        holds_no_field("the translation", &shown);
        let (translator, _) = common::user_holding(&app, "translator", &[]).await;
        let translator = UserContext::authenticated(
            translator,
            ["access content", "edit any content", "translate content"]
                .map(str::to_string)
                .to_vec(),
        );
        let items = app.state.items();
        items
            .save_translation(note, "it", "Una bella nota", &json!({}), &translator)
            .await
            .expect("save the title alone");
        let kept: Value = sqlx::query_scalar(
            "SELECT fields FROM item WHERE host_id = $1 AND kind = 8 AND language = 'it'",
        )
        .bind(note)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(kept[PRIVATE]["value"], SECRET);
        assert_eq!(kept[PUBLIC]["value"], OPEN);
        let guessed = json!({ PUBLIC: { "value": "cambiata" } });
        items
            .save_translation(note, "it", "Una nota", &guessed, &translator)
            .await
            .expect_err("a hidden field's words are not changed");
    });
}

/// The pages the published search index holds, as one text.
fn index_text(out: &std::path::Path) -> String {
    use trovato_search_index::decode::{decode_bundle, read_published};
    let bundle = read_published(out).expect("read the published index");
    let mut text = String::new();
    for index in decode_bundle(&bundle).expect("decode the published index") {
        for fragment in index.fragments.values() {
            text.push_str(&fragment.to_string());
        }
        for word in index.chunks.values().flat_map(|c| &c.words) {
            text.push_str(&word.word);
            text.push(' ');
        }
    }
    text
}

/// The static search index: the guarded value is never in it, an outage takes
/// every field out at the next cron run, though nothing was edited, and the
/// first run after the repair puts the unguarded one back, with no step of
/// anybody's. An index made while the guard fails to answer is made again too.
#[test]
fn the_search_index_loses_every_field_and_gets_them_back() {
    run_test(async {
        let site = Site::guarded("b663_index").await;
        let out = tempfile::tempdir().unwrap();
        let start = async || {
            let dir = out.path().to_path_buf();
            Box::pin(site.start_with(|config| config.runtime.pagefind_output_dir = dir)).await
        };
        let entry = "/static/pagefind/pagefind-entry.json";
        let app = start().await;
        common::ensure_plugin_tables(&app, "trovato_search");
        for field in [PRIVATE, PUBLIC] {
            app.state
                .search()
                .configure_field(TYPE, field, 'B')
                .await
                .unwrap();
        }
        make_note(&app, "Findable note").await;
        // One cron run of the index.
        let index = async |app: &TestApp| {
            let items = app.state.items();
            trovato_kernel::cron::maybe_rebuild_index(&app.db, out.path(), items, 100.0)
                .await
                .expect("index");
            index_text(out.path()).to_lowercase()
        };
        let (secret, open) = (SECRET.to_lowercase(), OPEN.to_lowercase());

        let whole = index(&app).await;
        assert!(whole.contains(&open) && !whole.contains(&secret), "{whole}");
        assert_eq!(get(&app, entry, "").await.0, 200, "it is served");
        // A mark a guard that once failed to answer left behind.
        sqlx::query("INSERT INTO search_index_incomplete DEFAULT VALUES")
            .execute(&app.db)
            .await
            .unwrap();
        drop(app);

        break_guard(&site);
        let app = start().await;
        // The index from before is given to nobody, though no run has replaced
        // it, and the search page searches on the server.
        assert_eq!(get(&app, entry, "").await.0, 404);
        assert!(
            page(&app, "/search?q=Findable", "")
                .await
                .contains("Findable note")
        );
        // A run that could not publish leaves the build owed.
        let blocked = out.path().join("a file");
        std::fs::write(&blocked, "").unwrap();
        trovato_kernel::cron::maybe_rebuild_index(&app.db, &blocked, app.state.items(), 100.0)
            .await
            .expect_err("nothing is published into a file");
        for run in ["the first", "the second"] {
            let without = index(&app).await;
            assert!(without.contains("findable"), "{without}");
            assert!(!without.contains(&open), "{run} run: {without}");
            assert!(!without.contains(&secret), "{run} run: {without}");
        }
        drop(app);

        site.write_guard();
        let app = start().await;
        let whole = index(&app).await;
        assert!(whole.contains(&open), "the public text is back: {whole}");
        assert!(!whole.contains(&secret), "{whole}");
        let whole_before = whole.matches(&open).count();
        let owed = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM search_index_incomplete")
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        assert_eq!(owed().await, 0, "nothing more is owed");

        // The guard traps while an edited item is indexed.
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        make_note(&app, "Another findable note").await;
        let partly = index(&app).await;
        assert!(!partly.contains(&secret), "{partly}");
        assert_eq!(owed().await, 1, "a whole build is owed");
        site.guard_mode("ok").await;
        // Ten minutes later.
        sqlx::query(
            "UPDATE search_index_incomplete SET rebuild_after = now() - interval '1 second'",
        )
        .execute(&app.db)
        .await
        .unwrap();
        let whole = index(&app).await;
        assert!(whole.contains("another"), "{whole}");
        assert!(
            whole.matches(&open).count() > whole_before,
            "the public text of both notes is there: {whole}"
        );
        assert!(!whole.contains(&secret), "{whole}");
        assert_eq!(owed().await, 0);
    });
}

/// A person's own data export leaves out the fields nobody but an administrator
/// may see now, and says so.
#[test]
fn a_data_export_leaves_the_fields_out_and_says_so() {
    run_test(async {
        let site = Site::guarded("b663_export").await;
        for broken in [false, true] {
            if broken {
                break_guard(&site);
            }
            let app = Box::pin(site.start()).await;
            let (person, cookies) =
                common::user_holding(&app, "exported", &["access content"]).await;
            let note = make_note(&app, "My note").await;
            sqlx::query("UPDATE item SET author_id = $1 WHERE id = $2")
                .bind(person)
                .bind(note)
                .execute(&app.db)
                .await
                .unwrap();
            // What the person says about themselves is fields too.
            let profile = trovato_kernel::content::profile_kind::for_editing(&app.db, person)
                .await
                .unwrap()
                .expect("the account's profile");
            let about = format!("About {OPEN}");
            sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
                .bind(profile)
                .bind(json!({ "about": { "value": about } }))
                .execute(&app.db)
                .await
                .unwrap();
            let export = page(&app, "/user/data-export.json", &cookies).await;
            assert!(export.contains("My note"), "{export}");
            assert_eq!(export.contains(&about), !broken, "{export}");
            assert_eq!(
                export.contains("unavailable at the moment"),
                broken,
                "{export}"
            );
            if broken {
                holds_no_field("the export", &export);
            } else {
                let value = format!("\"value\":\"{OPEN}\"");
                assert!(export.contains(&value), "the control: {export}");
            }
        }
    });
}
