#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The fields of a comment (BG11 part 10) while an enabled plugin that guards
//! fields is missing or fails: none leaves the site by any path that shows a
//! comment, and no save of a comment loses one or a value somebody typed.
//!
//! What is asked of content is in `field_guard_paths_test.rs`. The control of each
//! path is the same site with the plugin whole. Requires Postgres and Redis.

#[path = "common/comment_fields.rs"]
mod comment_fields;
mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use field_guard_site::{OPEN, PRIVATE, PUBLIC, SECRET, Site};
use field_guard_site::{admin, asked_by_a_plugin, break_guard, holds_no_field};
use field_guard_site::{member, page, visitor};
use serde_json::{Value, json};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The type of the comments, and of the content they are on.
const SAID: &str = "guarded_comment";
const TALKED: &str = "talked_note";
/// The plugin that writes down what each comment tap is sent.
const RECORDER: &str = "test_comment_taps";

/// A comment with both fields on a page everybody reads, its author, and one who
/// may edit every comment and is no administrator.
struct Talk {
    host: Uuid,
    comment: Uuid,
    author: (Uuid, String),
    moderator: (Uuid, String),
}

/// What of `path` a check of all of them says, by the kind of the reader.
type Read = Vec<(String, String)>;

/// Give the site comments whose type has the guarded field and the other one, and
/// the plugins comments need. Before the server starts.
async fn with_comments(site: &Site) {
    let added = [
        comment_fields::text(PRIVATE, "Private note"),
        comment_fields::text(PUBLIC, "Public note"),
    ];
    with_comments_of(site, &added).await;
}

/// One of the two files of [`RECORDER`].
fn recorder_file(extension: &str) -> Vec<u8> {
    let taps = common::project_root().join("plugins").join(RECORDER);
    std::fs::read(taps.join(format!("{RECORDER}.{extension}")))
        .unwrap_or_else(|e| panic!("{e}: build it with ./scripts/ci-build-plugins.sh"))
}

/// A plugin with every tap of [`RECORDER`], which a save asks as it asks that one,
/// and with no opinion: in a server that is started for another test, which would
/// compile the whole recorder for nothing.
fn listener_wat() -> String {
    let taps = ["comment_insert", "comment_update", "comment_delete"]
        .into_iter()
        .chain(["item_insert", "item_update", "item_delete"])
        .map(|tap| (tap, 1000, 2))
        .chain([("comment_access", 1010, 9)]);
    let functions: String = taps
        .map(|(tap, at, len)| {
            format!(
                r#"(func (export "tap_{tap}") (param i32 i32) (result i64)
                     (i64.or (i64.shl (i64.const {at}) (i64.const 32)) (i64.const {len})))"#
            )
        })
        .collect();
    format!(
        r#"(module (memory (export "memory") 3)
             (data (i32.const 1000) "{{}}") (data (i32.const 1010) "\"Neutral\"")
             {functions})"#
    )
}

/// Put the recorder itself in the place of [`listener_wat`], for a test that reads what
/// it wrote down. After [`with_comments`], before the server starts.
fn with_the_recorder(site: &Site) {
    let module = site.plugins.join(RECORDER).join(format!("{RECORDER}.wasm"));
    std::fs::write(module, recorder_file("wasm")).unwrap();
}

/// [`with_comments`], whose type adds the fields `added`.
async fn with_comments_of(site: &Site, added: &[Value]) {
    use trovato_kernel::models::item_type::{CreateItemType, ItemType};
    let manifest = String::from_utf8(recorder_file("info.toml")).unwrap();
    site.write(RECORDER, &manifest, &listener_wat());
    // It opens the comment screens by being enabled.
    let idle = field_guard_site::manifest("trovato_comments", "", "");
    let module = r#"(module (memory (export "memory") 1))"#;
    site.write("trovato_comments", &idle, module);
    for plugin in [RECORDER, "trovato_comments"] {
        site.enable(plugin).await;
    }
    for (name, kind, settings) in [
        (SAID, "comment", comment_fields::comment_settings(added)),
        (
            TALKED,
            "content",
            json!({ "fields": [], "comment_mode": "open", "comment_type": SAID }),
        ),
    ] {
        ItemType::upsert(
            site.pool(),
            CreateItemType {
                type_name: name.to_string(),
                label: name.to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: kind.to_string(),
            },
        )
        .await
        .expect("make the type");
    }
}

/// Write a comment of `author` holding both values, straight to the database.
async fn commented(app: &TestApp, host: Uuid, author: Uuid) -> Uuid {
    let id = common::comments::Seed::new(host, author, "Said aloud")
        .store(&app.db)
        .await;
    sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
        .bind(id)
        .bind(SAID)
        .bind(json!({ PRIVATE: SECRET, PUBLIC: OPEN }))
        .execute(&app.db)
        .await
        .unwrap();
    app.state.items().invalidate(id);
    id
}

/// What the open field holds in the older version of a [`Talk`]'s comment.
const OPEN_OF_OLD: &str = "Quokkaopen of old";

/// Make a [`Talk`]. The comment has an older version with other values, for the
/// screens of versions.
async fn talk(app: &TestApp) -> Talk {
    use comment_fields::{COMMENTER, EVERY_COMMENT, host_of};
    // On this server alone: a plugin that is enabled and has no files is a guard.
    let translation = "trovato_content_translation";
    app.state.set_plugin_enabled(translation, true);
    let host = host_of(app, TALKED, "Talked about").await;
    let author = common::user_holding(app, "said", COMMENTER).await;
    let held = [COMMENTER, EVERY_COMMENT].concat();
    let moderator = common::user_holding(app, "moderates", &held).await;
    let comment = commented(app, host, author.0).await;
    for (word, open) in [("Said before", OPEN_OF_OLD), ("Said aloud", OPEN)] {
        let whole = json!({ "body": { "value": word, "format": "plain_text" },
                            PRIVATE: SECRET, PUBLIC: open });
        let change = serde_json::from_value(json!({ "fields": whole })).unwrap();
        app.state
            .items()
            .update(comment, change, &admin())
            .await
            .expect("make a version");
    }
    Talk {
        host,
        comment,
        author,
        moderator,
    }
}

/// The gathers of comments: of the whole fields, of each, of every type, with an
/// exposed filter that offers its values, and in the order of the field.
async fn comment_gathers(app: &TestApp) -> Vec<&'static str> {
    let field = format!("fields.{PUBLIC}");
    let picked = json!([{ "field_name": "id" }, { "field_name": "fields" },
                        { "field_name": field, "label": "Public" },
                        { "field_name": format!("fields.{PRIVATE}"), "label": "Private" }]);
    let of_type = json!({ "base_table": "item", "kinds": ["comment"], "item_type": SAID });
    let exposed = json!({ "field": field, "operator": "equals", "value": null, "exposed": true });
    let mut offered = exposed.clone();
    offered["widget"] = json!({ "type": "dynamic_options", "source_field": field });
    let up = json!([{ "field": field, "direction": "asc" }]);
    let down = json!([{ "field": field, "direction": "desc" }]);
    let made = [
        ("said_whole", json!({})),
        ("said_picked", json!({ "fields": picked })),
        ("said_any_type", json!({ "item_type": null })),
        ("said_filter", json!({ "filters": [exposed] })),
        (
            "said_filter_any",
            json!({ "filters": [exposed], "item_type": null }),
        ),
        (
            "said_offers",
            json!({ "filters": [offered], "fields": [{ "field_name": "id" }] }),
        ),
        ("said_up", json!({ "sorts": up })),
        ("said_down", json!({ "sorts": down })),
    ];
    let mut ids = Vec::new();
    for (id, more) in made {
        let mut definition = of_type.clone();
        for (key, value) in more.as_object().unwrap() {
            definition[key] = value.clone();
        }
        let query = serde_json::from_value(json!({
            "query_id": id, "label": id, "definition": definition, "plugin": "core",
            "display": { "format": "table", "items_per_page": 10 },
        }))
        .unwrap();
        app.state.gather().register_query(query).await.unwrap();
        ids.push(id);
    }
    ids
}

/// Everything that shows a comment: its item's page and its own, the forms and
/// their previews, moderation, the JSON API, the versions and the other screens of
/// an item, gathers, the tools, what another plugin is given, and the export.
async fn everywhere_a_comment_is(app: &TestApp, talk: &Talk) -> Read {
    let (host, id) = (talk.host, talk.comment);
    let (author, moderator) = (&talk.author.1, &talk.moderator.1);
    let mut read = Read::new();
    let anywhere = [
        format!("/item/{host}"),
        format!("/api/v1/item/{host}/comments"),
        format!("/api/v1/comment/{id}"),
    ];
    let gathers = [
        "said_whole",
        "said_picked",
        "said_any_type",
        "said_filter",
        "said_offers",
        "said_up",
    ];
    for cookies in ["", author, moderator] {
        for path in &anywhere {
            read.push((path.clone(), page(app, path, cookies).await));
        }
        for gather in gathers {
            for path in [
                format!("/api/v1/query/{gather}/execute"),
                format!("/gather/{gather}"),
            ] {
                read.push((path.clone(), page(app, &path, cookies).await));
            }
        }
    }
    for (cookies, path) in [
        (author, format!("/comment/reply/{host}/{id}")),
        (author, format!("/comment/{id}/edit")),
        (moderator, format!("/comment/{id}/edit")),
        (moderator, "/admin/content/comments".to_string()),
        (moderator, format!("/admin/content/comments/{id}/edit")),
    ] {
        read.push((path.clone(), page(app, &path, cookies).await));
    }
    // The form under a preview, with the comment it answers above it.
    let from = format!("/comment/reply/{host}/{id}");
    let to = format!("/api/v1/item/{host}/comments");
    let parent = id.to_string();
    let pairs = [
        ("parent_id", parent.as_str()),
        ("body", "Not sent yet"),
        ("preview", "1"),
    ];
    let shown = comment_fields::submit(app, author, &from, "comment_form", &to, &pairs).await;
    assert!(shown.html.contains("Not sent yet"), "{}", shown.html);
    read.push(("the preview of an answer".to_string(), shown.html));
    // The edit form shown again for an error.
    let edit = format!("/comment/{id}/edit");
    let again =
        comment_fields::submit(app, author, &edit, "comment_edit", &edit, &[("body", "")]).await;
    assert_eq!(again.status, 422, "{}", again.html);
    read.push(("the edit form shown again".to_string(), again.html));
    // Every screen of an item, those that lead elsewhere followed.
    let all = comment_fields::versions(app, id).await;
    for path in comment_fields::item_pages(id, [all[0], all[all.len() - 1]]) {
        let answer = comment_fields::get(app, moderator, &path).await;
        read.push((path, answer.html));
    }
    let token = common::tool_token(app, talk.moderator.0).await;
    for (tool, input) in [
        ("item_get", json!({ "id": id })),
        ("item_list", json!({ "type": SAID })),
        ("gather_run", json!({ "query_id": "said_whole" })),
        ("search_query", json!({ "query": OPEN })),
    ] {
        let (_, body) = common::call_tool(app, &token, tool, input).await;
        read.push((format!("the tool {tool}"), body.to_string()));
    }
    for (func, input) in [
        ("get-item", id.to_string()),
        ("query-items", json!({ "type": SAID }).to_string()),
    ] {
        for user in [visitor(), member()] {
            let given = asked_by_a_plugin(app, user, func, &input).await;
            read.push((format!("a plugin's {func}"), given));
        }
    }
    let who = talk.author.0.to_string();
    let limit = app.state.rate_limiter().reset("data_export", &who).await;
    limit.expect("allow another export");
    let export = page(app, "/user/data-export.json", author).await;
    read.push(("the export".to_string(), export));
    read
}

/// The paths that show the unguarded field of a comment with the guard whole.
const SHOWN_WHOLE: &[&str] = &[
    "/item/",
    "/api/v1/item/",
    "/api/v1/comment/",
    "/api/v1/query/said_whole/",
    "/api/v1/query/said_picked/",
    "/api/v1/query/said_any_type/",
    "/gather/said_picked",
    "/comment/reply/",
    "/comment/",
    "/admin/content/comments",
    "/admin/content/comments/",
    "the preview of an answer",
    "the edit form shown again",
    "the tool gather_run",
    "the export",
];

/// No page, form, preview, answer, list, tool, plugin or export gives a field of
/// a comment while the plugin that guards fields fails or is missing, and the
/// comment itself is read as before: its words are not a field the guard was ever
/// asked about there.
#[test]
fn nothing_that_shows_a_comment_gives_a_field() {
    run_test(async {
        let site = Site::guarded("b663_said").await;
        with_comments(&site).await;
        let app = Box::pin(site.start()).await;
        comment_gathers(&app).await;
        let talk = talk(&app).await;
        let mut shown = Vec::new();
        for (what, text) in Box::pin(everywhere_a_comment_is(&app, &talk)).await {
            assert!(!text.contains(SECRET), "{what}: {text}");
            if text.contains(OPEN) {
                shown.push(what);
            }
        }

        for path in SHOWN_WHOLE {
            assert!(
                shown.iter().any(|what| what.starts_with(path)),
                "the control: {path} shows the open field, among {shown:?}"
            );
        }

        let closed = async |app: &TestApp, how: &str| {
            for (what, text) in Box::pin(everywhere_a_comment_is(app, &talk)).await {
                holds_no_field(&format!("while the guard {how}, {what}"), &text);

                if what.starts_with("/item/") && !what.contains(&talk.comment.to_string()) {
                    assert!(text.contains("Said aloud"), "the words stay: {text}");
                }
            }
            let export = page(app, "/api/v1/query/said_whole/execute", "").await;
            let found: Value = serde_json::from_str(&export).unwrap();
            assert_eq!(found["total"], json!(1), "the comment is listed: {found}");
        };
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        closed(&app, "traps").await;
        // What was hidden for a failure is shown again at once.
        site.guard_mode("ok").await;
        for path in [
            format!("/item/{}", talk.host),
            format!("/api/v1/comment/{}", talk.comment),
            "/api/v1/query/said_picked/execute".to_string(),
        ] {
            let whole = page(&app, &path, "").await;
            assert!(whole.contains(OPEN) && !whole.contains(SECRET), "{whole}");
        }
        drop(app);

        break_guard(&site);
        let app = Box::pin(site.start()).await;
        comment_gathers(&app).await;
        closed(&app, "is missing").await;
        // An administrator is shown both.
        let (_, boss) = common::owned_login(&app, "guards", true).await;
        let path = format!("/api/v1/comment/{}", talk.comment);
        let whole = page(&app, &path, &boss).await;
        assert!(whole.contains(OPEN) && whole.contains(SECRET), "{whole}");
    });
}

/// No cache keeps an item's page whose comments lack their fields because the guard
/// failed, nor is one kept from before given while the guard is missing.
#[test]
fn no_cache_keeps_a_thread_without_its_fields() {
    run_test(async {
        let site = Site::guarded("b663_said_cache").await;
        with_comments(&site).await;
        let cached = |config: &mut trovato_kernel::config::Config| {
            config.runtime.page_cache.ttl_secs = 300;
            config.runtime.edge_cache.max_age = 60;
            config.runtime.edge_cache.s_maxage = 600;
        };
        let app = Box::pin(site.start_with(cached)).await;
        let talk = talk(&app).await;
        // The language is in the address, or no answer is anyone else's.
        let path = format!("/it/item/{}", talk.host);
        let ask = async |app: &TestApp| {
            let request = Request::get(&path)
                .header(header::HOST, "guards.test")
                .body(Body::empty())
                .unwrap();
            let answer = app.request(request).await;
            let of = |name: &str| {
                let value = answer.headers().get(name);
                value.map_or(String::new(), |v| v.to_str().unwrap().to_lowercase())
            };
            let said = (of("cache-control"), of("x-trovato-page-cache"));
            let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
                .await
                .unwrap();
            let body = String::from_utf8_lossy(&body).into_owned();
            assert!(body.contains("Said aloud"), "{body}");
            (said.0, said.1, body)
        };
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        let (control, _, body) = ask(&app).await;
        holds_no_field("the thread", &body);
        assert!(control.contains("no-store"), "{control}");
        site.guard_mode("ok").await;
        for hit in ["miss", "hit"] {
            let (control, kept, body) = ask(&app).await;
            assert!(body.contains(OPEN) && !body.contains(SECRET), "{body}");
            assert!(control.contains("public"), "{control}");
            assert_eq!(kept, hit, "the control: a whole thread is kept");
        }
        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start_with(cached)).await;
        for _ in 0..2 {
            let (control, kept, body) = ask(&app).await;
            holds_no_field("the thread", &body);
            assert!(control.contains("no-store"), "{control}");
            assert_ne!(kept, "hit");
        }
    });
}

/// A gather of comments neither filters nor sorts by a field that is hidden, and
/// its total and the values its filter offers say nothing of it.
#[test]
fn a_gather_of_comments_is_not_steered_by_a_hidden_field() {
    run_test(async {
        let site = Site::guarded("b663_said_steer").await;
        with_comments(&site).await;
        let app = Box::pin(site.start()).await;
        comment_gathers(&app).await;
        let talk = talk(&app).await;
        let other = commented(&app, talk.host, talk.author.0).await;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(other)
            .bind(json!({ PUBLIC: "Aardvark" }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(other);
        let answers = async |app: &TestApp| {
            let mut said = Vec::new();
            for gather in ["said_filter", "said_filter_any"] {
                for word in ["Aardvark", "Nothing"] {
                    let path = format!("{gather}/execute?fields.{PUBLIC}={word}");
                    let answer = page(app, &format!("/api/v1/query/{path}"), "").await;
                    let answer: Value = serde_json::from_str(&answer).unwrap();
                    said.push(answer["total"].clone());
                }
            }
            let mut orders = Vec::new();
            for gather in ["said_up", "said_down"] {
                let answer = page(app, &format!("/api/v1/query/{gather}/execute"), "").await;
                let answer: Value = serde_json::from_str(&answer).unwrap();
                let rows = answer["data"].as_array().unwrap().iter();
                orders.push(rows.map(|row| row["id"].clone()).collect::<Vec<_>>());
            }
            (said, orders)
        };
        let (said, orders) = answers(&app).await;
        assert_eq!(said, [1, 0, 1, 0].map(|n| json!(n)), "the control");
        assert_ne!(orders[0], orders[1], "the control");
        let offers = async |app: &TestApp| {
            let html = page(app, "/gather/said_offers", "").await;
            html.contains("<option value=\"Aardvark\"")
        };
        assert!(offers(&app).await, "the control");

        let nothing_told = async |app: &TestApp, how: &str| {
            let (said, orders) = answers(app).await;
            assert_eq!(said[0], said[1], "the guard {how}: {said:?}");
            assert_eq!(said[2], said[3], "the guard {how}: {said:?}");
            assert_eq!(orders[0], orders[1], "the guard {how}");
            assert!(!offers(app).await, "the guard {how}");
        };
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        nothing_told(&app, "traps").await;
        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        comment_gathers(&app).await;
        nothing_told(&app, "is missing").await;
    });
}

/// A word of a field the plugin hides finds no comment, which says nothing of it with
/// an excluded word either; the words of the other field and of the body do. While the
/// guard fails, no field of a comment does.
#[test]
fn a_search_finds_no_comment_by_a_hidden_field() {
    run_test(async {
        let site = Site::guarded("p11_said_search").await;
        with_comments(&site).await;
        let app = Box::pin(site.start()).await;
        talk(&app).await;
        let searched = async |app: &TestApp, query: &str| {
            let found = page(app, &format!("/api/v1/search?q={query}"), "").await;
            let found: Value = serde_json::from_str(&found).unwrap();
            found["total"].as_i64().unwrap()
        };
        for (query, total) in [
            (OPEN.to_string(), 1),
            (SECRET.to_string(), 0),
            ("aloud".to_string(), 1),
            (format!("Talked+-{OPEN}"), 0),
            (format!("Talked+-{SECRET}"), 1),
            (format!("{OPEN}+{SECRET}"), 0),
            ("Talked".to_string(), 1),
        ] {
            assert_eq!(searched(&app, &query).await, total, "{query}");
        }

        let nothing_told = async |app: &TestApp, how: &str| {
            for word in [OPEN, SECRET] {
                assert_eq!(searched(app, word).await, 0, "{how}, {word}");
                let without = format!("Talked+-{word}");
                assert_eq!(searched(app, &without).await, 1, "{how}, -{word}");
            }
            assert_eq!(searched(app, "Talked").await, 1, "{how}");
        };
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        nothing_told(&app, "the guard traps").await;
        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        nothing_told(&app, "the guard is missing").await;
    });
}

/// What the comment `id` stores.
async fn held(app: &TestApp, id: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Saving a comment while its fields are hidden, by any form or by the API, keeps
/// every value its editor was not shown, and refuses a change to one and a guess of
/// it alike. A new comment is taken without them.
#[test]
fn a_save_of_a_comment_loses_no_hidden_field() {
    run_test(async {
        let site = Site::guarded("b663_said_saves").await;
        with_comments(&site).await;
        let app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        let id = talk.comment;
        let (author, moderator) = (&talk.author.1, &talk.moderator.1);
        let saves = async |app: &TestApp, how: &str| {
            let kept = async |word: &str| {
                let now = held(app, id).await;
                assert_eq!(now["body"]["value"], word, "the guard {how}: {now}");
                assert_eq!(now[PRIVATE], SECRET, "the guard {how}, {word}: {now}");
                assert_eq!(now[PUBLIC], OPEN, "the guard {how}, {word}: {now}");
            };
            let own = format!("/comment/{id}/edit");
            let moderated = format!("/admin/content/comments/{id}/edit");
            for (cookies, path, form, word) in [
                (author, &own, "comment_edit", "By its author"),
                (moderator, &moderated, "comment_edit_form", "By a moderator"),
            ] {
                let forged = [
                    ("body", word),
                    ("status", "1"),
                    (PUBLIC, "forged"),
                    (PRIVATE, "forged"),
                ];
                let answer = comment_fields::submit(app, cookies, path, form, path, &forged).await;
                let status = answer.status;
                assert!(status.is_redirection(), "{path}: {status}: {}", answer.html);
                kept(word).await;
            }
            let one = format!("/api/v1/comment/{id}");
            let sent = json!({ "body": "By the API" });
            let answer = comment_fields::send_json(app, author, "PUT", &one, &sent).await;
            assert_eq!(answer.status, 200, "{}", answer.html);
            holds_no_field("the answer to a save", &answer.html);
            kept("By the API").await;
            let item = format!("/item/{id}/edit");
            for (cookies, method, path) in [(author, "PUT", &one), (moderator, "POST", &item)] {
                for (field, right) in [(PUBLIC, OPEN), (PRIVATE, SECRET)] {
                    let mut told = Vec::new();
                    for value in [json!(right), json!("wrong"), Value::Null] {
                        let sent = json!({ "fields": { field: value } });
                        let answer =
                            comment_fields::send_json(app, cookies, method, path, &sent).await;
                        assert_eq!(answer.status, 403, "{path} {sent}: {}", answer.html);
                        told.push(answer.json()["message"].clone());
                    }
                    assert_eq!(told[0], told[1], "a guess is answered alike");
                    assert_eq!(told[0], told[2], "a guess is answered alike");
                }
            }
            kept("By the API").await;
            // The service, as a plugin or a tool saves.
            let mut may = UserContext::authenticated(talk.author.0, Vec::new());
            may.permissions = comment_fields::COMMENTER
                .iter()
                .map(|p| p.to_string())
                .collect();
            let change = serde_json::from_value(json!({ "title": "Titled" })).unwrap();
            let items = app.state.items();
            items.update(id, change, &may).await.expect("a new subject");
            kept("By the API").await;
            // An old version is not a way to change one: it held another value.
            let old: Uuid = sqlx::query_scalar(
                "SELECT id FROM item_revision WHERE item_id = $1 AND fields->>$2 = $3",
            )
            .bind(id)
            .bind(PUBLIC)
            .bind(OPEN_OF_OLD)
            .fetch_one(&app.db)
            .await
            .unwrap();
            let revert = format!("/item/{id}/revert/{old}");
            let from = format!("/item/{id}/revisions");
            let form = "revision_revert_form";
            let answer = comment_fields::submit(app, moderator, &from, form, &revert, &[]).await;
            holds_no_field("the answer to a revert", &answer.html);
            let now = held(app, id).await;
            assert_eq!(
                (&now[PUBLIC], &now[PRIVATE]),
                (&json!(OPEN), &json!(SECRET))
            );
            // A new comment.
            let pairs = [("body", "Another one"), (PUBLIC, "forged")];
            let answer = comment_fields::say(app, author, talk.host, &pairs).await;
            assert_eq!(answer.status, 303, "{}", answer.html);
            let last = comment_fields::stored(app, talk.host)
                .await
                .pop()
                .unwrap()
                .2;
            assert_eq!(last["body"]["value"], "Another one");
            assert!(last.get(PUBLIC).is_none_or(Value::is_null), "{last}");
        };
        // A form opened before the guard failed and sent while it does says that the
        // field cannot be emptied now and saves nothing. The other way round it never
        // asked for the field, and saves the rest. Neither writes nor empties it.
        let own = format!("/comment/{id}/edit");
        for (opened, sent) in [("ok", "trap"), ("trap", "ok")] {
            site.guard_mode(opened).await;
            app.state.items().flush_field_access_cache();
            let form = page(&app, &own, author).await;
            assert_eq!(form.contains(OPEN), opened == "ok", "{form}");
            site.guard_mode(sent).await;
            app.state.items().flush_field_access_cache();
            let pairs = [("body", "Meanwhile"), (PUBLIC, "")];
            let start = common::form_fields(&form, "comment_edit");
            let request = Request::post(&own)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(comment_fields::encoded(start, &pairs)))
                .unwrap();
            let answer = comment_fields::send(&app, author, request).await;
            let (status, words) = match opened {
                "ok" => (422, "Said aloud"),
                _ => (303, "Meanwhile"),
            };
            assert_eq!(answer.status, status, "{opened}, {sent}: {}", answer.html);
            if opened == "ok" {
                assert!(comment_fields::refused_beside(&answer.html, PUBLIC));
                assert!(answer.html.contains("Meanwhile"), "{}", answer.html);
                holds_no_field("the refusal", &answer.html);
            }
            let now = held(&app, id).await;
            assert_eq!(now["body"]["value"], words);
            assert_eq!(
                (&now[PUBLIC], &now[PRIVATE]),
                (&json!(OPEN), &json!(SECRET))
            );
        }
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        saves(&app, "traps").await;
        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        saves(&app, "is missing").await;
    });
}

/// The export of one who wrote comments and nothing else says that their fields are
/// left out, whether the guard is missing or fails while it is asked, and says
/// nothing of the kind with the guard whole.
#[test]
fn an_export_says_that_fields_of_comments_are_left_out() {
    run_test(async {
        let site = Site::guarded("b663_said_export").await;
        with_comments(&site).await;
        let mut app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        for how in ["ok", "trap", "missing"] {
            if how == "missing" {
                drop(app);
                break_guard(&site);
                app = Box::pin(site.start()).await;
            } else {
                site.guard_mode(how).await;
                app.state.items().flush_field_access_cache();
            }
            let who = talk.author.0.to_string();
            let limit = app.state.rate_limiter().reset("data_export", &who).await;
            limit.expect("allow another export");
            let export = page(&app, "/user/data-export.json", &talk.author.1).await;
            let export: Value = serde_json::from_str(&export).unwrap();
            let left_out = export["not_included"].to_string();
            assert!(export["comments"].to_string().contains("Said aloud"));
            assert_eq!(
                left_out.contains("fields of your comments"),
                how != "ok",
                "{how}: {left_out}"
            );
        }
    });
}

/// What a plugin is told everybody is shown of a comment (`public_fields`, what the
/// spam check judges and seals) holds no field while the guard fails.
#[test]
fn public_fields_hold_nothing_a_failing_guard_may_hide() {
    run_test(async {
        let site = Site::guarded("b663_said_public").await;
        with_comments(&site).await;
        with_the_recorder(&site);
        let mut app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        for (how, shown) in [("ok", true), ("trap", false), ("missing", false)] {
            if how == "missing" {
                drop(app);
                break_guard(&site);
                app = Box::pin(site.start()).await;
            } else {
                site.guard_mode(how).await;
                app.state.items().flush_field_access_cache();
            }
            let id = commented(&app, talk.host, talk.author.0).await;
            let one = format!("/api/v1/comment/{id}");
            let sent = json!({ "body": "Heard" });
            let answer = comment_fields::send_json(&app, &talk.author.1, "PUT", &one, &sent).await;
            assert_eq!(answer.status, 200, "{}", answer.html);
            let key = format!("plugin.{RECORDER}.c.{}", id.simple());
            let calls = trovato_kernel::models::SiteConfig::get(&app.db, &key)
                .await
                .unwrap()
                .expect("the tap was recorded");
            let calls = match calls {
                Value::String(raw) => serde_json::from_str(&raw).unwrap(),
                calls => calls,
            };
            let public = &calls[0]["payload"]["public_fields"];
            let expected = if shown {
                json!({ PUBLIC: OPEN })
            } else {
                json!({})
            };
            assert_eq!(public, &expected, "{how}: {calls}");
        }
    });
}

/// The form `form` of the page `from`, as it is drawn for `cookies` now.
async fn drawn(app: &TestApp, cookies: &str, from: &str, form: &str) -> String {
    let html = page(app, from, cookies).await;
    assert!(common::form_in(&html, form).is_some(), "{from}: {html}");
    common::form_fields(&html, form)
}

/// Post `start`, a form drawn before, to `to` with `pairs`.
async fn posted(
    app: &TestApp,
    cookies: &str,
    to: &str,
    start: &str,
    pairs: &[(&str, &str)],
) -> comment_fields::Answer {
    let request = Request::post(to)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::from(comment_fields::encoded(
            start.to_string(),
            pairs,
        )))
        .unwrap();
    comment_fields::send(app, cookies, request).await
}

/// Have the guard answer (`ok`) or fail (`trap`) from now on, about everything.
async fn guard_now(site: &Site, app: &TestApp, mode: &str) {
    site.guard_mode(mode).await;
    app.state.items().flush_field_access_cache();
}

/// What is typed into a field of any of the four comment forms while the guard fails
/// between drawing and sending it is refused beside the field, with nothing saved and
/// the words kept. What the comment holds by now is not in the answer, nor whether the
/// words are the same: they are compared with what the form showed. A field sent back
/// as it was shown is no change.
#[test]
fn a_typed_value_is_not_lost_when_the_guard_fails_before_it_is_sent() {
    run_test(async {
        const REFUSED: &str = "This field cannot be saved at the moment";
        let site = Site::guarded("b663_said_typed").await;
        with_comments(&site).await;
        let app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        let (host, id) = (talk.host, talk.comment);
        let (author, moderator) = (&talk.author.1, &talk.moderator.1);
        let create = format!("/api/v1/item/{host}/comments");
        let own = format!("/comment/{id}/edit");
        let moderated = format!("/admin/content/comments/{id}/edit");
        let count = async || comment_fields::stored(&app, host).await.len();

        for (from, parent) in [
            (format!("/item/{host}"), String::new()),
            (format!("/comment/reply/{host}/{id}"), id.to_string()),
        ] {
            for button in [None, Some(("preview", "1"))] {
                guard_now(&site, &app, "ok").await;
                let form = drawn(&app, author, &from, "comment_form").await;
                guard_now(&site, &app, "trap").await;
                let before = count().await;
                let mut pairs = vec![
                    ("parent_id", parent.as_str()),
                    ("body", "Kept words"),
                    (PUBLIC, "Typed here"),
                ];
                pairs.extend(button);
                let answer = posted(&app, author, &create, &form, &pairs).await;
                assert_eq!(answer.status, 422, "{from}: {}", answer.html);
                assert!(comment_fields::refused_beside(&answer.html, PUBLIC));
                for kept in [REFUSED, "Kept words", "Typed here"] {
                    assert!(
                        answer.html.contains(kept),
                        "{from}, {kept}: {}",
                        answer.html
                    );
                }
                assert!(!answer.html.contains(SECRET), "{}", answer.html);
                assert_eq!(count().await, before, "nothing is saved");

                // The answer is sent again once the guard is back.
                if button.is_none() {
                    guard_now(&site, &app, "ok").await;
                    let again = common::form_fields(&answer.html, "comment_form");
                    let sent = posted(&app, author, &create, &again, &pairs).await;
                    assert_eq!(sent.status, 303, "{}", sent.html);
                    let last = comment_fields::stored(&app, host).await.pop().unwrap().2;
                    assert_eq!(last[PUBLIC], "Typed here", "{last}");
                }
            }
            // One that says nothing in the field is taken without it.
            guard_now(&site, &app, "ok").await;
            let form = drawn(&app, author, &from, "comment_form").await;
            guard_now(&site, &app, "trap").await;
            let pairs = [("parent_id", parent.as_str()), ("body", "Without it")];
            let answer = posted(&app, author, &create, &form, &pairs).await;
            assert_eq!(answer.status, 303, "{from}: {}", answer.html);
        }

        // The admin's forms are shown again with 200.
        for (cookies, path, name, refusal) in [
            (author, &own, "comment_edit", 422),
            (moderator, &moderated, "comment_edit_form", 200),
        ] {
            // Somebody else changes the value before the form is sent.
            let now = "Changed since";
            let hold = async |value: &str| {
                sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                    .bind(id)
                    .bind(json!({ PUBLIC: value }))
                    .execute(&app.db)
                    .await
                    .unwrap();
                app.state.items().invalidate(id);
            };
            let open = async || {
                hold(OPEN).await;
                guard_now(&site, &app, "ok").await;
                let form = drawn(&app, cookies, path, name).await;
                hold(now).await;
                guard_now(&site, &app, "trap").await;
                form
            };
            let mut told = Vec::new();
            for typed in [now, "Another word", ""] {
                let form = open().await;
                let before = held(&app, id).await;
                let pairs = [("body", "Edited words"), ("status", "1"), (PUBLIC, typed)];
                let answer = posted(&app, cookies, path, &form, &pairs).await;
                assert_eq!(answer.status, refusal, "{path}, {typed}: {}", answer.html);
                assert!(comment_fields::refused_beside(&answer.html, PUBLIC));
                for kept in [REFUSED, "Edited words", typed] {
                    assert!(
                        answer.html.contains(kept),
                        "{path}, {kept}: {}",
                        answer.html
                    );
                }
                assert!(
                    typed == now || !answer.html.contains(now),
                    "{}",
                    answer.html
                );
                for hidden in [SECRET, OPEN] {
                    assert!(!answer.html.contains(hidden), "{path}: {}", answer.html);
                }
                assert_eq!(held(&app, id).await, before, "nothing is saved");
                if !typed.is_empty() {
                    told.push(comment_fields::settled(&answer.html, &[(typed, "TYPED")]));
                }
            }
            assert_eq!(told[0], told[1], "a right and a wrong guess read alike");

            // As it was shown, whatever is there now: no change of the field.
            let form = open().await;
            let pairs = [("body", "Words alone"), ("status", "1"), (PUBLIC, OPEN)];
            let answer = posted(&app, cookies, path, &form, &pairs).await;
            assert!(answer.status.is_redirection(), "{path}: {}", answer.html);
            let after = held(&app, id).await;
            assert_eq!(after["body"]["value"], "Words alone");
            assert_eq!(
                (&after[PUBLIC], &after[PRIVATE]),
                (&json!(now), &json!(SECRET))
            );
            hold(OPEN).await;
        }
    });
}

/// While the guard fails or is missing, a listing of comments that its maker narrowed
/// by a comment's own fields lists what it lists without the guard's failure, one that
/// reads the parent of a joined comment too. One narrowed by an added field lists
/// nothing, and nobody finds the words of a comment by a filter or an order of their
/// own.
#[test]
fn a_fixed_filter_on_a_comments_own_fields_lists_while_the_guard_fails() {
    run_test(async {
        let site = Site::guarded("b663_said_fixed").await;
        with_comments(&site).await;
        let mut app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        let answer = commented(&app, talk.host, talk.author.0).await;
        let below = commented(&app, talk.host, talk.author.0).await;
        for (child, parent) in [(answer, talk.comment), (below, answer)] {
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(child)
                .bind(json!({ "parent": parent,
                              "body": { "value": "Answered aloud", "format": "plain_text" } }))
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(child);
        }
        let make = async |app: &TestApp| {
            let fixed = |field: &str, operator: &str, value: Value| json!([{ "field": field, "operator": operator, "value": value }]);
            let up = json!([
                { "name": "beside", "target_table": "item", "join_type": "inner",
                  "local_field": "host_id", "foreign_field": "host_id",
                  "conditions": [{ "field": "fields.parent", "operator": "is_null",
                                   "value": null }] }]);
            let threads = json!([
                { "name": "said", "target_table": "item", "join_type": "inner",
                  "local_field": "id", "foreign_field": "host_id",
                  "conditions": [{ "field": "fields.parent", "operator": "is_null",
                                   "value": null }] }]);
            let asked = json!([{ "field": "fields.body", "operator": "contains", "value": null,
                                 "exposed": true }]);
            let by_address = json!([{ "field": "fields.body", "operator": "contains",
                                      "value": { "url_arg": "word" } }]);
            let joined = json!([{ "field_name": "id" },
                { "field_name": "fields.body", "table_alias": "beside", "label": "words" }]);
            for typed in [true, false] {
                for (name, more) in [
                    (
                        "top",
                        json!({ "filters": fixed("fields.parent", "is_null", Value::Null) }),
                    ),
                    (
                        "whole",
                        json!({ "filters": fixed("fields.tombstone", "is_null", Value::Null) }),
                    ),
                    (
                        "aloud",
                        json!({ "filters": fixed("fields.body", "contains", json!("Answered")) }),
                    ),
                    ("beside", json!({ "relationships": up })),
                    (
                        "threads",
                        json!({ "relationships": threads, "kinds": ["content"], "item_type": TALKED }),
                    ),
                    (
                        "added",
                        json!({ "filters": fixed(&format!("fields.{PUBLIC}"), "contains", json!(OPEN)) }),
                    ),
                    ("asked", json!({ "filters": asked })),
                    ("address", json!({ "filters": by_address })),
                    (
                        "sorted",
                        json!({ "sorts": [{ "field": "fields.body", "direction": "asc" }] }),
                    ),
                    (
                        "sorted_down",
                        json!({ "sorts": [{ "field": "fields.body", "direction": "desc" }] }),
                    ),
                    ("joined", json!({ "relationships": up, "fields": joined })),
                ] {
                    let mut definition = json!({ "base_table": "item", "kinds": ["comment"] });
                    if typed {
                        definition["item_type"] = json!(SAID);
                    }
                    for (key, value) in more.as_object().unwrap() {
                        definition[key] = value.clone();
                    }
                    let id = format!("own_{name}_{typed}");
                    let query = serde_json::from_value(json!({
                        "query_id": id, "label": id, "definition": definition, "plugin": "core",
                        "display": { "format": "table", "items_per_page": 10 },
                    }))
                    .unwrap();
                    app.state.gather().register_query(query).await.unwrap();
                }
            }
        };
        make(&app).await;
        for how in ["ok", "trap", "missing"] {
            if how == "missing" {
                drop(app);
                break_guard(&site);
                app = Box::pin(site.start()).await;
                make(&app).await;
            } else {
                guard_now(&site, &app, how).await;
            }
            for typed in [true, false] {
                let run = async |name: &str, query: &str| -> Value {
                    if how == "trap" {
                        // Each asks the guard itself.
                        app.state.items().flush_field_access_cache();
                    }
                    let path = format!("/api/v1/query/own_{name}_{typed}/execute{query}");
                    serde_json::from_str(&page(&app, &path, "").await).unwrap()
                };
                for (name, total) in [
                    ("top", 1),
                    ("whole", 3),
                    ("aloud", 2),
                    ("beside", 3),
                    ("threads", 1),
                ] {
                    let found = run(name, "").await;
                    assert_eq!(
                        found["total"],
                        json!(total),
                        "{how}, {name}, {typed}: {found}"
                    );
                }
                // The background export, which asks outside any request.
                if how != "trap" {
                    let exported = async |name: &str, word: &str| {
                        let gathers = app.state.gather();
                        let query = gathers.get_query(&format!("own_{name}_{typed}")).unwrap();
                        let context = trovato_kernel::gather::QueryContext {
                            viewer: Some(visitor()),
                            url_args: [("word".to_string(), word.to_string())].into(),
                            ..Default::default()
                        };
                        let plan = gathers.prepare_export(&query.definition, &context).await;
                        let plan = plan.unwrap_or_else(|e| panic!("{name}: {e:?}"));
                        let window = gathers.export_window(&plan, None, 10).await.unwrap();
                        window.rows.len()
                    };
                    assert_eq!(exported("aloud", "").await, 2, "{how}, {typed}");
                    let hits = if how == "ok" { 2 } else { 0 };
                    assert_eq!(
                        exported("address", "Answered").await,
                        hits,
                        "{how}, {typed}"
                    );
                    assert_eq!(exported("address", "Nothing").await, 0, "{how}, {typed}");
                }
                let added = run("added", "").await;
                let open = if how == "ok" { 3 } else { 0 };
                assert_eq!(added["total"], json!(open), "{how}, {typed}: {added}");
                if how == "ok" {
                    let hit = run("asked", "?fields.body=Answered").await;
                    assert_eq!(hit["total"], json!(2), "the control: {hit}");
                    let hit = run("address", "?word=Answered").await;
                    assert_eq!(hit["total"], json!(2), "the control: {hit}");
                    let whole = run("joined", "").await.to_string();
                    assert!(whole.contains("aloud"), "the control: {whole}");
                    continue;
                }
                let hit = run("asked", "?fields.body=Answered").await;
                let miss = run("asked", "?fields.body=Nothing").await;
                assert_eq!(hit["total"], json!(3), "{how}, {typed}: {hit}");
                assert_eq!(hit["total"], miss["total"], "{how}, {typed}");
                let hit = run("address", "?word=Answered").await;
                let miss = run("address", "?word=Nothing").await;
                assert_eq!(hit["total"], miss["total"], "{how}, {typed}");
                let order = |found: Value| -> Vec<Value> {
                    let rows = found["data"].as_array().unwrap().iter();
                    rows.map(|row| row["id"].clone()).collect()
                };
                let (up, down) = (run("sorted", "").await, run("sorted_down", "").await);
                assert_eq!(order(up), order(down), "{how}, {typed}");
                let words = run("joined", "").await.to_string();
                assert!(!words.contains("aloud"), "{how}, {typed}: {words}");
            }
        }
    });
}

/// While a required field is hidden from everybody by a guard that fails or is missing,
/// a new comment is refused with the words that say so, by the form and by the API, and
/// not for a field that is not there to fill in. A field somebody just left empty is
/// still asked for.
#[test]
fn a_hidden_required_field_says_that_comments_cannot_be_taken() {
    run_test(async {
        const CLOSED: &str = "Comments cannot be taken at the moment";
        let site = Site::guarded("b663_said_required").await;
        with_comments_of(&site, &[comment_fields::rating(true)]).await;
        let mut app = Box::pin(site.start()).await;
        let (_, author) = common::user_holding(&app, "said", comment_fields::COMMENTER).await;
        let host = comment_fields::host_of(&app, TALKED, "Rated").await;
        let api = format!("/api/v1/item/{host}/comments");
        for how in ["ok", "trap", "missing"] {
            if how == "missing" {
                drop(app);
                break_guard(&site);
                app = Box::pin(site.start()).await;
            } else {
                guard_now(&site, &app, how).await;
            }
            let fails = how != "ok";
            let form = comment_fields::say(&app, &author, host, &[("body", "Unrated")]).await;
            assert_eq!(form.status, 422, "{how}: {}", form.html);
            assert!(form.html.contains("Unrated"), "{}", form.html);
            assert_eq!(form.html.contains(CLOSED), fails, "{how}: {}", form.html);
            let asked = "Rating is required";
            assert_eq!(form.html.contains(asked), !fails, "{how}: {}", form.html);
            for fields in [json!({}), json!({ "rating": 4 })] {
                let filled = fields.get("rating").is_some();
                if filled && !fails {
                    continue;
                }
                let sent = json!({ "body": "Unrated", "fields": fields });
                let answer = comment_fields::send_json(&app, &author, "POST", &api, &sent).await;
                let status = if fails { 503 } else { 422 };
                assert_eq!(answer.status, status, "{how}: {}", answer.html);
                assert_eq!(
                    answer.html.contains(CLOSED),
                    fails,
                    "{how}: {}",
                    answer.html
                );
            }
            assert!(comment_fields::stored(&app, host).await.is_empty(), "{how}");
        }
        // An administrator is shown the field. What they fill in is not taken either: a
        // plugin hears of the comment here, and could not be told who sees the value.
        let (_, boss) = common::owned_login(&app, "guards", true).await;
        let form = page(&app, &format!("/item/{host}"), &boss).await;
        assert!(form.contains("name=\"rating\""), "{form}");
        let filled = [("body", "Rated by the boss"), ("rating", "4")];
        let answer = comment_fields::say(&app, &boss, host, &filled).await;
        assert_eq!(answer.status, 422, "{}", answer.html);
        assert!(answer.html.contains(CLOSED), "{}", answer.html);
        assert!(answer.html.contains("Rated by the boss"));
        assert!(comment_fields::stored(&app, host).await.is_empty());
    });
}

/// What is typed is kept, too, in a field the form showed because of another that its
/// writer could not change there: the form asked for no choice that hid it.
#[test]
fn a_typed_value_is_not_lost_where_another_field_shows_it() {
    run_test(async {
        let site = Site::guarded("b663_said_shown_by").await;
        let shown_by = |mut field: Value, by: &str, equals: &str| {
            field["settings"]["visible_when"] = json!({ "field": by, "equals": equals });
            field
        };
        with_comments_of(
            &site,
            &[
                comment_fields::text(PRIVATE, "Private note"),
                shown_by(comment_fields::text(PUBLIC, "Public note"), PRIVATE, SECRET),
                comment_fields::text("reason", "Reason"),
                shown_by(
                    comment_fields::text("other", "Other reason"),
                    "reason",
                    "else",
                ),
            ],
        )
        .await;
        let app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        let (id, author) = (talk.comment, &talk.author.1);
        let own = format!("/comment/{id}/edit");
        // `pairs` posted into a form drawn before the guard failed, and the answer.
        let post_late = async |pairs: &[(&str, &str)]| {
            guard_now(&site, &app, "ok").await;
            let form = drawn(&app, author, &own, "comment_edit").await;
            guard_now(&site, &app, "trap").await;
            posted(&app, author, &own, &form, pairs).await
        };
        // Sent back as it was shown, it is no change, and the words are saved.
        let answer = post_late(&[("body", "Edited words"), (PUBLIC, OPEN)]).await;
        assert_eq!(answer.status, 303, "{}", answer.html);
        let before = held(&app, id).await;
        assert_eq!(before["body"]["value"], "Edited words");
        let kept = (&before[PUBLIC], &before[PRIVATE]);
        assert_eq!(kept, (&json!(OPEN), &json!(SECRET)));

        // A choice made on the form stays there with what it shows.
        let both = [(PUBLIC, OPEN), ("reason", "else"), ("other", "Said why")];
        let answer = post_late(&both).await;
        assert_eq!(answer.status, 422, "{}", answer.html);
        for name in ["reason", "other"] {
            assert!(comment_fields::refused_beside(&answer.html, name), "{name}");
        }
        assert!(answer.html.contains("Said why"), "{}", answer.html);
        let by = "data-visible-when-field=\"reason\"";
        assert!(answer.html.contains(by), "{}", answer.html);

        let pairs = [("body", "Edited again"), (PUBLIC, "Typed here")];
        let mut answer = post_late(&pairs).await;
        assert_eq!(answer.status, 422, "{}", answer.html);
        assert!(comment_fields::refused_beside(&answer.html, PUBLIC));
        assert!(answer.html.contains("Typed here"), "{}", answer.html);
        // Nor does the page hide it, or name what decides whether it is shown.
        for hidden in [SECRET, "data-visible-when"] {
            assert!(!answer.html.contains(hidden), "{}", answer.html);
        }
        assert_eq!(held(&app, id).await, before, "nothing is saved");
        // Sent again it is refused again, and saved once the guard is back.
        for (how, status) in [("trap", 422), ("ok", 303)] {
            guard_now(&site, &app, how).await;
            let again = common::form_fields(&answer.html, "comment_edit");
            answer = posted(&app, author, &own, &again, &pairs).await;
            assert_eq!(answer.status, status, "{how}: {}", answer.html);
        }
        assert_eq!(held(&app, id).await[PUBLIC], "Typed here");
    });
}

/// A new value of a comment is not saved while nobody can say whether everybody is
/// shown it: the guard answers about the writer, or its answer was remembered, and
/// fails when it is asked about a visitor. What a plugin judges (`public_fields`) would
/// lack the value, which the next page shows. Without a new value the save goes on.
#[test]
fn no_value_is_saved_that_the_spam_check_would_miss() {
    run_test(async {
        const CLOSED: &str = "Comments cannot be taken at the moment";
        let site = Site::guarded("b663_said_judged").await;
        with_comments(&site).await;
        let app = Box::pin(site.start()).await;
        let talk = talk(&app).await;
        let (host, id, author) = (talk.host, talk.comment, &talk.author.1);
        let own = format!("/comment/{id}/edit");
        let create = format!("/api/v1/item/{host}/comments");
        let one = format!("/api/v1/comment/{id}");
        let start = async || {
            guard_now(&site, &app, "anonymous").await;
            let new = drawn(&app, author, &format!("/item/{host}"), "comment_form").await;
            let edit = drawn(&app, author, &own, "comment_edit").await;
            (new, edit)
        };
        let count = async || comment_fields::stored(&app, host).await.len();
        let (new, edit) = start().await;
        let (before, held_before) = (count().await, held(&app, id).await);
        let typed = [("body", "Judged"), (PUBLIC, "Unjudged")];
        for (to, form) in [(&create, &new), (&own, &edit)] {
            let answer = posted(&app, author, to, form, &typed).await;
            assert_eq!(answer.status, 422, "{to}: {}", answer.html);
            for kept in [CLOSED, "Judged", "Unjudged"] {
                assert!(answer.html.contains(kept), "{to}, {kept}: {}", answer.html);
            }
        }
        let sent = json!({ "body": "Judged", "fields": { PUBLIC: "Unjudged" } });
        for (method, to) in [("POST", &create), ("PUT", &one)] {
            let answer = comment_fields::send_json(&app, author, method, to, &sent).await;
            assert_eq!(answer.status, 503, "{to}: {}", answer.html);
            assert!(answer.html.contains(CLOSED), "{to}: {}", answer.html);
        }
        // An item save by an administrator, whom the guard is not asked about.
        let mut whole = held_before.clone();
        whole[PUBLIC] = json!("Unjudged");
        let change = serde_json::from_value(json!({ "fields": whole })).unwrap();
        let refused = app.state.items().update(id, change, &admin()).await;
        assert!(refused.unwrap_err().to_string().contains(CLOSED));
        assert_eq!(count().await, before, "nothing is saved");
        assert_eq!(held(&app, id).await, held_before, "nothing is saved");

        // Nothing new for a plugin to judge.
        let (new, edit) = start().await;
        let answer = posted(&app, author, &create, &new, &[("body", "Words alone")]).await;
        assert_eq!(answer.status, 303, "{}", answer.html);
        let pairs = [("body", "Words alone"), (PUBLIC, OPEN)];
        let answer = posted(&app, author, &own, &edit, &pairs).await;
        assert_eq!(answer.status, 303, "{}", answer.html);
        // And with the guard back the value is taken.
        guard_now(&site, &app, "ok").await;
        let answer = comment_fields::send_json(&app, author, "PUT", &one, &sent).await;
        assert_eq!(answer.status, 200, "{}", answer.html);
        assert_eq!(held(&app, id).await[PUBLIC], "Unjudged");
    });
}

/// A limit on the words of comments, from a release that offered one, goes on keeping a
/// listing narrowed by them empty while the guard is missing.
#[test]
fn a_limit_on_the_words_holds_while_the_guard_is_missing() {
    run_test(async {
        let site = Site::guarded("b663_said_limit").await;
        with_comments(&site).await;
        let limited = async |app: &TestApp, on: bool| {
            sqlx::query(
                "UPDATE item_type SET settings = jsonb_set(settings, '{fields,0,settings}', $2) \
                 WHERE type = $1",
            )
            .bind(SAID)
            .bind(json!({ "access": { "view": on } }))
            .execute(site.pool())
            .await
            .unwrap();
            app.state.content_types().reload_from_db().await.unwrap();
            app.state.items().flush_field_access_cache();
        };
        let mut told = Vec::new();
        // A start for the guard alone: the types are read again for a limit.
        for broken in [false, true] {
            if broken {
                break_guard(&site);
            }
            let app = Box::pin(site.start()).await;
            let author = common::user_holding(&app, "said", comment_fields::COMMENTER).await;
            let host = comment_fields::host_of(&app, TALKED, "Talked about").await;
            commented(&app, host, author.0).await;
            let query = serde_json::from_value(json!({
                "query_id": "own_words", "label": "own_words", "plugin": "core",
                "definition": { "base_table": "item", "kinds": ["comment"], "item_type": SAID,
                    "filters": [{ "field": "host_id", "operator": "equals", "value": host },
                        { "field": "fields.body", "operator": "contains", "value": "aloud" }] },
                "display": { "format": "table", "items_per_page": 10 },
            }))
            .unwrap();
            app.state.gather().register_query(query).await.unwrap();
            for on in [false, true] {
                limited(&app, on).await;
                let found = page(&app, "/api/v1/query/own_words/execute", "").await;
                let found: Value = serde_json::from_str(&found).unwrap();
                told.push(found["total"].clone());
            }
        }
        assert_eq!(told, [1, 0, 1, 0].map(|n| json!(n)));
    });
}
