#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A field of a comment that links to an item (BG11 part 10): who may not open the item
//! is shown no link and told of none, and a save keeps a link its writer was not shown.
//!
//! Requires Postgres and Redis (the shared `TestApp`).

mod common;
#[path = "common/comment_fields.rs"]
mod fields;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use fields::*;
use serde_json::{Value, json};
use trovato_kernel::models::item_type::{CreateItemType, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// A gather's row of a comment has no link to an item its viewer may not open,
/// however the gather names the field, and none tells what the link says by the
/// rows it lists, their order or a filter's choices. Who may open the item finds
/// it in the comment's row. A link to an item everybody may open is in everybody's
/// row, and text that only looks like a link is text.
#[test]
fn a_gather_of_comments_gives_no_link_to_an_item_its_viewer_may_not_open() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let types = app.state.content_types();
        let open = trovato_kernel::content::field_limits::FieldLimits {
            view: false,
            edit: false,
        };
        types
            .set_field_limits(&s.comments, &[("mood".to_string(), open)])
            .await
            .expect("no limit");
        for name in ["see", "sees", "open"] {
            types
                .add_field(&s.comments, name, name, "link")
                .await
                .expect("a link");
        }
        let shut = host_of(app, &host_type(app, None).await, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let word = format!("merger{}", suffix());
        let link = json!({ "target_item": shut, "title": word });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(s.comment)
            .bind(json!({ "see": link, "sees": [away, link],
                          "open": { "target_item": s.host, "title": "Open to all" },
                          "mood": json!({ "target_item": Uuid::nil(), "title": "typed" })
                              .to_string() }))
            .execute(&app.db)
            .await
            .unwrap();
        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let relation = json!([{ "name": "said", "target_table": "item", "join_type": "inner",
                                "local_field": "id", "foreign_field": "host_id" }]);
        let boss = administrator(app).await;
        let mut told = Vec::new();
        for (field, kept) in [
            ("fields.see", None),
            ("fields.sees", Some("Away")),
            ("fields.see.title", None),
            ("fields", Some("Away")),
            ("fields", Some("typed")),
            ("fields", Some("Open to all")),
            ("fields.open", Some("Open to all")),
            ("fields.mood", Some("typed")),
        ] {
            let listed = json!({ "base_table": "item", "kinds": ["comment"], "filters": [on_host],
                "fields": [{ "field_name": "id" }, { "field_name": field, "label": "told" }] });
            let joined = json!({ "base_table": "item", "item_type": s.host_name,
                "relationships": relation, "fields": [{ "field_name": "id" },
                    { "field_name": field, "table_alias": "said", "label": "told" }] });
            for (what, definition) in [("listed", listed), ("joined", joined)] {
                let id = gather(app, definition).await;
                let run = format!("/api/v1/query/{id}/execute");
                let html = page(app, "", &run).await;
                let all: Value = serde_json::from_str(&html).unwrap();
                assert_eq!(all["total"], json!(2), "{what}, {field}: {html}");
                if html.contains(&word) || html.contains(&shut.to_string()) {
                    told.push(format!("{what}, {field}: {html}"));
                }
                let hides = matches!(field, "fields.see" | "fields.sees" | "fields");
                if what == "listed" && hides {
                    let html = page(app, &boss, &run).await;
                    assert!(html.contains(&word), "{field}: {html}");
                }
                if what == "listed"
                    && let Some(kept) = kept
                {
                    assert!(html.contains(kept), "{field}: {html}");
                }
            }
        }
        for (field, value, total) in [("see", word.as_str(), 0), ("mood", "typed", 1)] {
            let said = json!({ "field": format!("fields.{field}"), "operator": "contains",
                               "value": value });
            let chosen = json!({ "base_table": "item", "kinds": ["comment"],
                                 "filters": [on_host, said] });
            let id = gather(app, chosen).await;
            let html = page(app, "", &format!("/api/v1/query/{id}/execute")).await;
            if serde_json::from_str::<Value>(&html).unwrap()["total"] != json!(total) {
                told.push(format!("chosen by {field}: {html}"));
            }
        }
        // The order: what the link says moves no row.
        let id = gather(
            app,
            json!({ "base_table": "item", "kinds": ["comment"], "filters": [on_host],
                    "fields": [{ "field_name": "id" }],
                    "sorts": [{ "field": "fields.see", "direction": "asc" }] }),
        )
        .await;
        let mut orders = Vec::new();
        for title in ["aaaa", "zzzz"] {
            for (id, title) in [(s.comment, title), (s.other, "mmmm")] {
                sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                    .bind(id)
                    .bind(json!({ "see": { "target_item": shut, "title": title } }))
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
            let html = page(app, "", &format!("/api/v1/query/{id}/execute")).await;
            orders.push(serde_json::from_str::<Value>(&html).unwrap()["data"].clone());
        }
        if orders[0] != orders[1] {
            told.push(format!("the order: {orders:?}"));
        }
        // The values a filter offers, to an administrator and to a visitor.
        let id = gather(
            app,
            json!({ "base_table": "item", "kinds": ["comment"], "item_type": s.comments,
                    "filters": [on_host, { "field": "fields.see", "operator": "equals",
                        "value": null, "exposed": true,
                        "widget": { "type": "dynamic_options", "source_field": "fields.see" } }],
            }),
        )
        .await;
        for cookies in [boss.as_str(), ""] {
            let html = page(app, cookies, &format!("/gather/{id}")).await;
            // The rows below the form show it to who may open the item.
            let form = html.split("</form>").next().unwrap();
            if form.contains("zzzz") {
                told.push(format!("the choices: {form}"));
            }
        }
        assert!(told.is_empty(), "told: {told:#?}");
    });
}

/// An include of a gather of comments is matched on what a filter of it could read: no
/// link to an item, for nobody, and neither a hidden field nor a value left under a
/// name the comment type has no field for. A page that is called what such a value
/// says would tell of it by being listed beside the comment. Content is matched on its
/// own links as before, and a comment on its other values.
#[test]
fn an_include_is_not_matched_on_a_comments_link_to_an_item() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let types = app.state.content_types();
        for (name, kind) in [("see", "link"), ("plain", "text")] {
            types
                .add_field(&s.comments, name, name, kind)
                .await
                .expect("a field");
        }
        let pages = host_type(app, None).await;
        let shut = host_of(app, &pages, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        let items = app.state.items();
        items
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let said = ["draft", "left", "plain"].map(|what| format!("{what} {}", suffix()));
        let [draft, left, plain] = &said;
        for title in [draft, left, plain, &s.word] {
            host_of(app, &pages, title).await;
        }
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(s.comment)
            .bind(json!({ "see": { "target_item": shut, "title": draft },
                          "left": left, "plain": plain }))
            .execute(&app.db)
            .await
            .unwrap();
        // An item whose own link and text say the same.
        types
            .add_field(&s.host_name, "see", "See", "link")
            .await
            .expect("a link");
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(s.host)
            .bind(json!({ "see": { "target_item": shut, "title": draft } }))
            .execute(&app.db)
            .await
            .unwrap();
        items.invalidate(s.host);
        items.invalidate(s.comment);

        let boss = administrator(app).await;
        let include = |definition: Value, parent: &str, child: &str| {
            json!({ "definition": definition, "parent_field": parent, "child_field": child,
                    "singular": false })
        };
        let titled = json!({ "base_table": "item", "item_type": pages,
                             "fields": [{ "field_name": "id" }, { "field_name": "title" }] });
        let comments = json!({ "base_table": "item", "kinds": ["comment"],
                               "item_type": s.comments });
        let on_host = json!([{ "field": "host_id", "operator": "equals", "value": s.host }]);
        let host = json!({ "base_table": "item", "item_type": s.host_name });
        let id = json!({ "field_name": "id" });
        let whole = json!([id, { "field_name": "fields" }]);
        let labelled = json!([id, { "field_name": "fields.see", "label": "fields" }]);
        let column = json!([id, { "field_name": "fields.plain", "label": "told" }]);
        let all = json!([]);
        let mut wrong = Vec::new();
        for (fields, parent, visitor, administrator) in [
            (&all, "fields.see.title", false, false),
            (&whole, "fields.see.title", false, false),
            (&labelled, "fields.title", false, false),
            (&all, "fields.left", false, false),
            (&whole, "fields.left", false, false),
            (&all, "fields.mood", false, true),
            (&all, "fields.plain", true, true),
            (&whole, "fields.plain", true, true),
            (&column, "told", true, true),
        ] {
            let mut listed = comments.clone();
            listed["fields"] = fields.clone();
            let mut inner = listed.clone();
            listed["filters"] = on_host.clone();
            listed["includes"] = json!({ "found": include(titled.clone(), parent, "title") });
            inner["includes"] = listed["includes"].clone();
            // The same one level down, under the item the comments are on.
            inner["fields"]
                .as_array_mut()
                .unwrap()
                .extend((*fields != all).then(|| json!({ "field_name": "host_id" })));
            let mut above = host.clone();
            above["includes"] = json!({ "said": include(inner, "id", "host_id") });
            for (what, definition) in [("listed", listed), ("nested", above)] {
                let id = gather(app, definition).await;
                let run = format!("/api/v1/query/{id}/execute");
                for (who, cookies, finds) in [
                    ("visitor", "", visitor),
                    ("administrator", boss.as_str(), administrator),
                ] {
                    let answer: Value =
                        serde_json::from_str(&page(app, cookies, &run).await).expect("the rows");
                    let rows = match what {
                        "listed" => &answer["data"],
                        _ => &answer["data"][0]["said"],
                    };
                    let rows = rows.as_array().expect("the comments");
                    assert_eq!(rows.len(), 2, "{what}, {parent}: {answer}");
                    let found = rows
                        .iter()
                        .any(|row| !row["found"].as_array().expect("an include").is_empty());
                    if found != finds {
                        wrong.push(format!("{what}, {parent}, {who}: {found} in {fields}"));
                    }
                }
            }
        }
        // Comments matched to the page they name, and content on its own link.
        let found = async |definition: Value| {
            let id = gather(app, definition).await;
            let run = format!("/api/v1/query/{id}/execute");
            let answer: Value = serde_json::from_str(&page(app, "", &run).await).unwrap();
            let rows = answer["data"].as_array().unwrap().clone();
            assert!(!rows.is_empty(), "{answer}");
            rows.iter()
                .map(|row| row["found"].as_array().unwrap().len())
                .sum::<usize>()
        };
        for (child, finds) in [
            ("fields.see.title", 0),
            ("fields.left", 0),
            ("fields.plain", 1),
        ] {
            let mut above = titled.clone();
            above["includes"] = json!({ "found": include(comments.clone(), "title", child) });
            let found = found(above).await;
            if found != finds {
                wrong.push(format!("comments by {child}: {found}"));
            }
        }
        let mut above = host.clone();
        above["includes"] =
            json!({ "found": include(titled.clone(), "fields.see.title", "title") });
        assert_eq!(found(above).await, 1, "content is matched as before");
        assert!(wrong.is_empty(), "matched: {wrong:#?}");
    });
}

/// The whole of a comment's fields, by which a gather may be ordered or filtered, reads
/// as empty where it holds a link to an item or a value left under no field: neither
/// the order nor an answer to a visitor's guess says what those hold. A comment
/// without them is found and ordered by its fields.
#[test]
fn the_whole_of_a_comments_fields_tells_of_no_link_by_filter_or_order() {
    run_test(async {
        let app = shared_app().await;
        let link = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                           "required": false, "cardinality": 1, "settings": {} });
        let comments = comment_type(app, &[link, text("free", "Free")]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 whole").await;
        let shut = host_of(app, &host_name, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        let items = app.state.items();
        items
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let mut said = Vec::new();
        for _ in 0..2 {
            let writer = admin().id;
            let seed = common::comments::Seed::new(host, writer, "same");
            said.push(seed.store(&app.db).await);
        }
        let store = async |id: Uuid, fields: Value| {
            sqlx::query("UPDATE item SET type = $2, fields = fields - 'see' - 'left' - 'free' || $3 WHERE id = $1")
                .bind(id)
                .bind(&comments)
                .bind(fields)
                .execute(&app.db)
                .await
                .unwrap();
        };
        // Of one type: an order by every field is dropped while any comment type
        // listed hides one.
        let listing = |sorts: Value| {
            json!({ "base_table": "item", "kinds": ["comment"], "item_type": comments,
                    "fields": [{ "field_name": "id" }], "sorts": sorts,
                    "filters": [{ "field": "host_id", "operator": "equals", "value": host }] })
        };
        let ids = async |run: &str| -> Vec<Value> {
            let answer: Value = serde_json::from_str(&page(app, "", run).await).unwrap();
            let rows = answer["data"].as_array().unwrap();
            rows.iter().map(|row| row["id"].clone()).collect()
        };
        let ordered = gather(
            app,
            listing(json!([{ "field": "fields", "direction": "asc" }])),
        )
        .await;
        let run = format!("/api/v1/query/{ordered}/execute");
        let says = |name: &str, word: &str| match name {
            "see" => json!({ "see": { "target_item": shut, "title": word } }),
            name => json!({ name: word }),
        };
        let mut told = Vec::new();
        for (name, moves) in [("see", false), ("left", false), ("free", true)] {
            let mut orders = Vec::new();
            for word in ["aaaa", "zzzz"] {
                store(said[0], says(name, word)).await;
                store(said[1], says(name, "mmmm")).await;
                orders.push(ids(&run).await);
            }
            if (orders[0] != orders[1]) != moves {
                told.push(format!("the order by {name}: {orders:?}"));
            }
        }
        let mut chosen = listing(json!([]));
        let asks = json!({ "field": "fields", "operator": "equals", "value": null,
                           "exposed": true });
        chosen["filters"].as_array_mut().unwrap().push(asks.clone());
        let chosen = gather(app, chosen).await;
        for (name, finds) in [("see", 0), ("left", 0), ("free", 1)] {
            store(said[0], says(name, "merger")).await;
            store(said[1], json!({})).await;
            let guess: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                .bind(said[0])
                .fetch_one(&app.db)
                .await
                .unwrap();
            let run = format!("/api/v1/query/{chosen}/execute?");
            // A value that is JSON itself, sent as the text of it.
            let guess = json!(guess.to_string()).to_string();
            let found = ids(&encoded(run, &[("fields", &guess)])).await;
            if found.len() != finds {
                told.push(format!("a guess of {name}: {found:?}"));
            }
        }
        assert!(told.is_empty(), "told: {told:#?}");
    });
}

/// The rows of content are as they were: a link left under another field stays
/// as it is stored.
#[test]
fn a_gather_of_content_gives_a_link_left_under_another_field_as_before() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        app.state
            .content_types()
            .replace(
                &item_type,
                &item_type,
                None,
                json!({ "fields": [text("was", "Was")] }),
            )
            .await
            .unwrap();
        let item = host_of(app, &item_type, "bg11p10 was").await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({ "was": { "target_item": item, "title": "Merger with Acme" } }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(item);
        let filter = json!([{ "field": "fields.was", "operator": "contains", "value": "Acme" }]);
        for fields in [
            json!([]),
            json!([{ "field_name": "id" }, { "field_name": "fields" }]),
            json!([{ "field_name": "id" }, { "field_name": "fields.was" }]),
            json!([{ "field_name": "id" }, { "field_name": "fields.was.title" }]),
        ] {
            let id = gather(
                app,
                json!({ "base_table": "item", "item_type": item_type, "filters": filter,
                        "fields": fields }),
            )
            .await;
            let html = page(app, "", &format!("/api/v1/query/{id}/execute")).await;
            assert!(html.contains("Merger with Acme"), "{fields}: {html}");
        }
    });
}

/// A link in the export leads nowhere the person may not go, as on the comment's
/// page: one to an item they may not open is left out with its text, one they may
/// open stays as it is stored. What a reference names is the id the page's own
/// data give, seen or not. Both as the API gives the comment to the same person.
#[test]
fn a_persons_export_has_no_link_to_an_item_they_may_not_open() {
    run_test(async {
        let app = shared_app().await;
        let target = host_type(app, None).await;
        let field = |name: &str, kind: Value, many: bool| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": if many { -1 } else { 1 }, "settings": {} })
        };
        let added = [
            field("links", json!("Link"), true),
            field("link", json!("Link"), false),
            field("near", json!({ "RecordReference": target }), false),
        ];
        let comments = comment_type(app, &added).await;
        let host = host_of(app, &host_type(app, Some(&comments)).await, "bg11p10 said").await;
        let open = host_of(app, &target, "bg11p10 open").await;
        let shut = host_of(app, &target, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let shown = json!({ "target_item": open, "title": "Open to all" });
        let bare = json!({ "target_item": open });
        let secret = json!({ "target_item": shut, "title": "Merger with Acme" });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        let gone = json!({ "target_item": Uuid::now_v7(), "title": "Long gone" });
        let mut held = COMMENTER.to_vec();
        held.push("view any content");
        for (permissions, opens) in [(COMMENTER, false), (held.as_slice(), true)] {
            let (who, cookies) = account(app, "bg11p10-links", permissions).await;
            let id = common::comments::Seed::new(host, who, "in my words")
                .store(&app.db)
                .await;
            sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                .bind(id)
                .bind(&comments)
                .bind(
                    json!({ "links": [shown, secret, bare, away, gone], "link": secret,
                              "near": shut }),
                )
                .execute(&app.db)
                .await
                .unwrap();
            let export = get(app, &cookies, "/user/data-export.json").await;
            assert_eq!(export.status, StatusCode::OK, "{}", export.html);
            let export = export.json();
            let given = &export["comments"][0]["trovato:fields"];
            let expected = if opens {
                json!({ "links": [shown, secret, bare, away], "link": secret, "near": shut })
            } else {
                json!({ "links": [shown, bare, away], "near": shut })
            };
            assert_eq!(given, &expected);
            let api = get(app, &cookies, &format!("/api/v1/item/{host}/comments")).await;
            let api = api.json().to_string();
            assert!(api.contains(&expected.to_string()), "{expected}: {api}");
        }
    });
}

/// Every way a comment type can be given a field: from the screen, in one call, by a
/// file, as a whole and by a statement of anybody's. None takes a field that is no
/// link under a name the type ever used for one, whatever its comments hold, and each
/// says so. A link may have the name again, another field another name, and a type
/// made after this one is deleted has no names behind it.
#[test]
fn a_name_a_comment_type_used_for_links_is_no_other_fields() {
    use trovato_kernel::config_storage::DirectConfigStorage;
    use trovato_kernel::config_storage::yaml::{export_config, import_config};
    run_test(async {
        let app = shared_app().await;
        let link = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                           "required": false, "cardinality": 1, "settings": {} });
        let comments = comment_type(app, &[link, text("free", "Free")]).await;
        let says = "The name see was used for links on this comment type. Choose another name \
                    for the new field.";
        let types = app.state.content_types();
        let storage = DirectConfigStorage::new(app.db.clone());
        let whole = tempfile::tempdir().unwrap();
        export_config(&storage, &app.db, whole.path(), false)
            .await
            .expect("export");
        let file = format!("item_type.{comments}.yml");
        let yaml = std::fs::read_to_string(whole.path().join(&file)).unwrap();
        // The type's file, with `see` as a field of `kind`.
        let import = async |kind: Value| {
            let mut entity: Value = serde_yml::from_str(&yaml).unwrap();
            let fields = entity.pointer_mut("/settings/fields").unwrap();
            for field in fields.as_array_mut().unwrap() {
                if field["field_name"] == json!("see") {
                    field["field_type"] = kind.clone();
                }
            }
            let dir = tempfile::tempdir().unwrap();
            let yaml = serde_yml::to_string(&entity).unwrap();
            std::fs::write(dir.path().join(&file), yaml).unwrap();
            let done = import_config(&storage, &app.db, dir.path(), false).await;
            types.reload_from_db().await.unwrap();
            done.map_or_else(|e| format!("{e:#}"), |_| String::new())
        };
        let boss = administrator(app).await;
        let screen = format!("/admin/structure/types/{comments}/fields");
        let has = async || {
            let row = ItemType::find_by_type(&app.db, &comments).await.unwrap();
            row.unwrap().settings["fields"]
                .to_string()
                .contains("\"see\"")
        };
        let plain = json!({ "Text": { "max_length": null } });
        let mut taken = Vec::new();
        let told = import(plain.clone()).await;
        if !told.contains(says) {
            taken.push(format!("a link made a text by a file: {told}"));
        }
        types.delete_field(&comments, "see").await.expect("delete");

        let form = submit(
            app,
            &boss,
            &screen,
            &format!("manage_fields_{comments}"),
            &format!("{screen}/add"),
            &[("label", "See"), ("name", "see"), ("field_type", "text")],
        )
        .await;
        if !form.html.contains(says) || has().await {
            taken.push(format!("the screen: {}", form.status));
            let _ = types.delete_field(&comments, "see").await;
        }
        let added = types.add_field(&comments, "see", "See", "integer").await;
        if !added.is_err_and(|e| e.to_string() == says) || has().await {
            taken.push("one call".to_string());
            let _ = types.delete_field(&comments, "see").await;
        }
        let told = import(plain).await;
        if !told.contains(says) || has().await {
            taken.push(format!("a file: {told}"));
            let _ = types.delete_field(&comments, "see").await;
        }
        let settings = comment_settings(&[text("see", "See")]);
        let replaced = types
            .replace(&comments, &comments, None, settings.clone())
            .await;
        if !replaced.is_err_and(|e| format!("{e:#}").contains(says)) || has().await {
            taken.push("the whole type".to_string());
            let _ = types.delete_field(&comments, "see").await;
        }
        let stored = sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(&comments)
            .bind(&settings)
            .execute(&app.db)
            .await;
        if !stored.is_err_and(|e| e.to_string().contains(says)) {
            taken.push("a statement".to_string());
        }
        assert!(taken.is_empty(), "{taken:#?}");

        types.reload_from_db().await.unwrap();
        types
            .add_field(&comments, "see", "See", "link")
            .await
            .expect("a link again");
        types
            .add_field(&comments, "other", "Other", "text")
            .await
            .expect("another name");
        types
            .update_field(&comments, "free", "Freed", false, 1)
            .await
            .expect("another label");

        // The type goes from everywhere, and its names with it.
        for sql in [
            "DELETE FROM site_item_type WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            sqlx::query(sql)
                .bind(&comments)
                .execute(&app.db)
                .await
                .unwrap();
        }
        ItemType::upsert(
            &app.db,
            CreateItemType {
                type_name: comments.clone(),
                label: comments.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Subject".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: "comment".to_string(),
            },
        )
        .await
        .expect("a new type of the name");
    });
}

/// A background export gives of the links in its rows what the page gives the same
/// viewer: none to an item they may not open, in a column or in the whole of the
/// fields, of content and of comments.
#[test]
fn a_background_export_gives_no_link_to_an_item_its_viewer_may_not_open() {
    run_test(async {
        let app = shared_app().await;
        let link = |name: &str| {
            json!({ "field_name": name, "field_type": "Link", "label": name, "required": false,
                    "cardinality": 1, "settings": {} })
        };
        let comments = comment_type(app, &[link("see"), link("open")]).await;
        let content = host_type(app, Some(&comments)).await;
        app.state
            .content_types()
            .replace(
                &content,
                &content,
                None,
                json!({ "comment_type": comments, "comment_mode": "open",
                        "fields": [link("see"), link("open")] }),
            )
            .await
            .unwrap();
        let host = host_of(app, &content, "bg11p10 exported").await;
        let shut = host_of(app, &host_type(app, None).await, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let id = common::comments::Seed::new(host, Uuid::nil(), "said")
            .store(&app.db)
            .await;
        let held = json!({ "see": { "target_item": shut, "title": "Merger with Acme" },
                           "open": { "target_item": host, "title": "Open to all" } });
        for (item, item_type) in [(host, &content), (id, &comments)] {
            sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                .bind(item)
                .bind(item_type)
                .bind(&held)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let gathers = app.state.gather();
        let mut told = Vec::new();
        for (kind, item_type) in [("content", &content), ("comment", &comments)] {
            for fields in [
                json!([]),
                json!([{ "field_name": "id" }, { "field_name": "fields" }]),
                json!([{ "field_name": "id" }, { "field_name": "fields.see" },
                       { "field_name": "fields.open" }]),
            ] {
                let definition = serde_json::from_value(json!({
                    "base_table": "item", "kinds": [kind], "item_type": item_type,
                    "fields": fields }))
                .unwrap();
                let reads = vec!["access content".to_string()];
                let reader = UserContext::authenticated(Uuid::now_v7(), reads);
                for (viewer, opens) in [(reader, false), (admin(), true)] {
                    let context = trovato_kernel::gather::QueryContext {
                        viewer: Some(viewer),
                        ..Default::default()
                    };
                    let plan = gathers
                        .prepare_export(&definition, &context)
                        .await
                        .unwrap_or_else(|e| panic!("{kind}: {e:?}"));
                    let window = gathers.export_window(&plan, None, 10).await.unwrap();
                    assert_eq!(window.rows.len(), 1, "{kind}: {window:?}");
                    let row = window.rows[0].to_string();
                    assert!(row.contains("Open to all"), "{kind}, {fields}: {row}");
                    let holds = row.contains("Merger") || row.contains(&shut.to_string());
                    if holds != opens {
                        told.push(format!("{kind}, {fields}, may open {opens}: {row}"));
                    }
                }
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// Nobody loses a link they are not shown by saving a comment, whichever way they
/// save it, and nobody is told of it: a field left out or cleared stays as it is, the
/// edit form holds neither the item nor the text, also in a field that has to be
/// filled in, and who may not change the field gets the same answer as where nothing
/// is stored. A value given takes the place of the link. Who may open the item sees
/// the link and clears it, and content is saved as it was.
#[test]
fn a_save_of_a_comment_keeps_the_links_its_writer_is_not_shown() {
    use trovato_kernel::content::field_limits::FieldLimits;
    run_test(async {
        let app = shared_app().await;
        let link = |name: &str, required: bool| {
            json!({ "field_name": name, "field_type": "Link", "label": name, "required": required,
                    "cardinality": 1, "settings": {} })
        };
        let fields = [link("see", false), link("must", true), text("note", "Note")];
        let comments = comment_type(app, &fields).await;
        let host = host_of(app, &host_type(app, Some(&comments)).await, "bg11p10 kept").await;
        let target = host_type(app, None).await;
        let shut = host_of(app, &target, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let (who, cookies) = account(app, "bg11p10-keep", COMMENTER).await;
        let raw = common::tool_token(app, who).await;
        let id = common::comments::Seed::new(host, who, "said")
            .store(&app.db)
            .await;
        let secret = json!({ "target_item": shut, "title": "Merger with Acme" });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        let gone = json!({ "target_item": Uuid::now_v7(), "title": "Long gone" });
        let read = async || -> Value {
            sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let reset = async |see: Option<&Value>| {
            let mut fields = json!({ "must": secret, "note": "first" });
            if let Some(see) = see {
                fields["see"] = see.clone();
            }
            sqlx::query("UPDATE item SET type = $2, fields = (fields - 'see') || $3 WHERE id = $1")
                .bind(id)
                .bind(&comments)
                .bind(fields)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(id);
        };
        let body = json!({ "value": "said", "format": "plain_text" });
        let uri = format!("/api/v1/comment/{id}");
        let edit = format!("/comment/{id}/edit");
        // Send `sent` by `door`: the answer's status.
        let save = async |door: &str, sent: &Value| {
            let mut fields = sent.clone();
            if door == "the API" {
                let change = json!({ "fields": fields });
                return send_json(app, &cookies, "PUT", &uri, &change).await.status;
            }
            fields["body"] = body.clone();
            let input = json!({ "id": id, "fields": fields });
            common::call_tool(app, &raw, "item_update", input).await.0
        };
        const DOORS: [&str; 2] = ["the API", "the tool"];
        let mut lost = Vec::new();
        // A field holds one link. A list, which only a caller of the database can
        // store, is left as it is whatever is sent.
        let list = json!([away, secret]);
        let cases = [
            ("left out", &secret, json!({}), &secret),
            ("cleared", &secret, json!({ "see": null }), &secret),
            ("another", &secret, json!({ "see": away }), &away),
            ("a list, another", &list, json!({ "see": away }), &list),
            (
                "one that leads nowhere",
                &gone,
                json!({ "see": away }),
                &away,
            ),
        ];
        for (what, stored, mut sent, expected) in cases {
            sent["note"] = json!("second");
            for door in DOORS {
                reset(Some(stored)).await;
                let status = save(door, &sent).await;
                let now = read().await;
                let kept = (&now["see"], &now["must"]) == (expected, &secret);
                if status != StatusCode::OK || now["note"] != json!("second") || !kept {
                    lost.push(format!("{what}, {door}: {status} {now}"));
                }
            }
        }
        reset(Some(&secret)).await;
        let html = page(app, &cookies, &edit).await;
        for told in [shut.to_string().as_str(), "Merger with Acme"] {
            if html.contains(told) {
                lost.push(format!("the form holds {told}"));
            }
        }
        let pairs = [("body", "said"), ("note", "second")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let now = read().await;
        if answer.status != StatusCode::SEE_OTHER
            || [&now["see"], &now["must"], &now["note"]] != [&secret, &secret, &json!("second")]
        {
            lost.push(format!("the form untouched: {} {now}", answer.html));
        }

        // Who may see the field and not change it is told nothing either.
        let shut_to_change = FieldLimits {
            view: false,
            edit: true,
        };
        let types = app.state.content_types();
        types
            .set_field_limits(&comments, &[("see".to_string(), shut_to_change)])
            .await
            .expect("limit the field");
        for sent in [json!({ "see": null }), json!({ "see": [] })] {
            for door in DOORS {
                let mut told = Vec::new();
                for stored in [Some(&secret), None] {
                    reset(stored).await;
                    told.push(save(door, &sent).await);
                }
                if told[0] != told[1] {
                    lost.push(format!("{sent}, {door}: {told:?}"));
                }
            }
        }
        types
            .set_field_limits(&comments, &[("see".to_string(), FieldLimits::default())])
            .await
            .expect("open the field");
        assert!(lost.is_empty(), "{lost:#?}");

        // Who is shown the link takes it away.
        reset(Some(&secret)).await;
        let boss = administrator(app).await;
        let html = page(app, &boss, &edit).await;
        assert!(html.contains("Merger with Acme"), "{html}");
        let address = format!("/item/{shut}");
        let pairs = [
            ("body", "said"),
            ("must", &address),
            ("must_title", "Merger with Acme"),
        ];
        let answer = submit(app, &boss, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let now = read().await;
        assert_eq!((now.get("see"), &now["must"]), (None, &secret));

        // Content is saved as it is sent.
        let content = host_type(app, None).await;
        types
            .replace(
                &content,
                &content,
                None,
                json!({ "fields": [link("see", false)] }),
            )
            .await
            .unwrap();
        let gated = app
            .state
            .items()
            .gate_field_writes(
                &UserContext::anonymous(),
                &content,
                Some(&json!({})),
                Some(&json!({ "see": secret })),
            )
            .await
            .unwrap_or_else(|_| panic!("content"));
        assert_eq!(gated, Some(json!({})));
    });
}

/// A comment type with the Link field `see` and the texts `note` and `why`, under
/// `rules`; a comment of an account on an item of its own; and an unpublished item the
/// account may not open.
struct Linked {
    comments: String,
    who: Uuid,
    cookies: String,
    comment: Uuid,
    shut: Uuid,
    link: Value,
}

impl Linked {
    async fn new(app: &TestApp, rules: Value, more: &[&str]) -> Self {
        let see = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                          "required": false, "cardinality": 1, "settings": {} });
        let fields = [see, text("note", "Note"), text("why", "Why")];
        let comments = comment_type(app, &fields).await;
        let mut settings = comment_settings(&fields);
        settings["rules"] = rules;
        app.state
            .content_types()
            .replace(&comments, &comments, None, settings)
            .await
            .expect("the rules");
        let host = host_of(
            app,
            &host_type(app, Some(&comments)).await,
            "bg11p10 linked",
        )
        .await;
        let shut = host_of(app, &host_type(app, None).await, "bg11p10 shut").await;
        let held: Vec<&str> = COMMENTER.iter().chain(more).copied().collect();
        let (who, cookies) = account(app, "bg11p10-linked", &held).await;
        let comment = common::comments::Seed::new(host, who, "said")
            .store(&app.db)
            .await;
        let linked = Self {
            comments,
            who,
            cookies,
            comment,
            shut,
            link: json!({ "target_item": shut, "title": "Merger with Acme" }),
        };
        linked.publish(app, 0).await;
        linked
    }

    /// Show the item the link names to everybody, or to nobody.
    async fn publish(&self, app: &TestApp, status: i16) {
        let status = serde_json::from_value(json!({ "status": status })).unwrap();
        let items = app.state.items();
        items.update(self.shut, status, &admin()).await.unwrap();
    }

    /// Store `extra` beside the comment's text, and nothing else.
    async fn hold(&self, app: &TestApp, extra: Value) {
        sqlx::query(
            "UPDATE item SET type = $2, \
             fields = jsonb_build_object('body', fields -> 'body') || $3 WHERE id = $1",
        )
        .bind(self.comment)
        .bind(&self.comments)
        .bind(extra)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.items().invalidate(self.comment);
    }

    /// Run `save`, and store `extra` in the comment once it waits for the comment's
    /// row: after it was judged, before it is written. An index that another test builds
    /// concurrently waits for this transaction too, as for every open one, by its virtual id.
    async fn meanwhile<T>(&self, app: &TestApp, extra: Value, save: impl Future<Output = T>) -> T {
        let mut other = app.db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "UPDATE item SET fields = fields || $2 WHERE id = $1 RETURNING pg_backend_pid()",
        )
        .bind(self.comment)
        .bind(extra)
        .fetch_one(&mut *other)
        .await
        .unwrap();
        let done = std::cell::Cell::new(false);
        let save = async {
            let answer = save.await;
            done.set(true);
            answer
        };
        let store = async {
            loop {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks held JOIN pg_locks waits \
                     ON waits.transactionid = held.transactionid AND NOT waits.granted \
                     WHERE held.pid = $1 AND held.granted)",
                )
                .bind(holder)
                .fetch_one(&app.db)
                .await
                .unwrap();
                if waits {
                    break;
                }
                assert!(!done.get(), "the save waits for the comment");
                tokio::task::yield_now().await;
            }
            other.commit().await.unwrap();
        };
        tokio::join!(save, store).0
    }

    async fn fields(&self, app: &TestApp) -> Value {
        sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(self.comment)
            .fetch_one(&app.db)
            .await
            .unwrap()
    }
}

/// A link that was not shown when a form was drawn stays when the form is saved as it
/// was drawn, though its writer may open the item by then: from the comment's own form
/// and the moderator's, also when the form came back with an error in between. The form
/// drawn next shows the link, and then clearing it takes it away.
#[test]
fn a_link_shown_only_after_the_form_was_drawn_is_not_cleared_by_it() {
    run_test(async {
        let app = shared_app().await;
        let s = Linked::new(
            app,
            json!([]),
            &["administer comments", "access administration"],
        )
        .await;
        let own = format!("/comment/{}/edit", s.comment);
        let moderate = format!("/admin/content/comments/{}/edit", s.comment);
        let post = async |uri: &str, form: &str, html: &str, pairs: &[(&str, &str)]| {
            let body = encoded(common::form_fields(html, form), pairs);
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                .body(Body::from(body))
                .unwrap();
            send(app, &s.cookies, request).await
        };
        let untouched = [
            ("body", "said"),
            ("note", "n"),
            ("see", ""),
            ("see_title", ""),
            ("status", "1"),
        ];
        let long = "x".repeat(400);
        let wrong = [("subject", long.as_str()), ("see", ""), ("status", "1")];
        let types = app.state.content_types();
        let require = async |required: bool| {
            let done = types.update_field(&s.comments, "see", "See", required, 1);
            done.await.expect("required or not");
        };
        let mut lost = Vec::new();
        for (uri, form) in [(&own, "comment_edit"), (&moderate, "comment_edit_form")] {
            for (refused_first, required) in [(false, false), (true, false), (false, true)] {
                require(required).await;
                s.publish(app, 0).await;
                s.hold(app, json!({ "see": s.link })).await;
                let mut html = page(app, &s.cookies, uri).await;
                assert!(!html.contains(&s.shut.to_string()), "{html}");
                s.publish(app, 1).await;
                if refused_first {
                    html = post(uri, form, &html, &wrong).await.html;
                    assert!(common::form_in(&html, form).is_some(), "{html}");
                }
                let status = post(uri, form, &html, &untouched).await.status;
                let now = s.fields(app).await;
                let saved = status == StatusCode::SEE_OTHER && now["note"] == json!("n");
                if !saved || now["see"] != s.link {
                    lost.push(format!(
                        "{form}, refused first {refused_first}, required {required}: {status} {now}"
                    ));
                }
            }
            require(false).await;
            s.hold(app, json!({ "see": s.link })).await;
            let html = page(app, &s.cookies, uri).await;
            assert!(html.contains("Merger with Acme"), "{html}");
            let answer = post(uri, form, &html, &untouched).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
            assert_eq!(s.fields(app).await.get("see"), None, "{form}");
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// What a form `drawn` posts by itself, with `token` in place of its own: one is good for
/// one submission, and a session keeps few.
fn renewed(drawn: &str, token: &str) -> String {
    let kept = drawn.split('&').filter(|pair| !pair.starts_with("_token="));
    let token = format!("_token={token}");
    kept.chain([token.as_str()]).collect::<Vec<_>>().join("&")
}

/// The tokens the page `html` was given, for its forms and its scripts.
fn tokens_in(html: &str) -> Vec<String> {
    [r#"name="_token" value=""#, r#"name="csrf-token" content=""#]
        .iter()
        .flat_map(|before| html.split(before).skip(1))
        .filter_map(|rest| Some(rest.split_once('"')?.0.to_string()))
        .collect()
}

/// What a save by either edit form does to a Link, by every case there is. The form was
/// drawn showing the link A to an item, or none (none was stored, or its item was
/// hidden); since then the comment came to hold none, A or another link B; and the items
/// of both are open to the writer, hidden from them or gone. Every save succeeds and
/// stores the rest of the form. What the comment then holds in the field:
///
/// | drawn | posted                             | stored after the save               |
/// |-------|------------------------------------|-------------------------------------|
/// | none  | untouched                          | what it held                        |
/// | none  | no address, a text, the box ticked | what it held                        |
/// | none  | no address, the box ticked         | what it held                        |
/// | A     | untouched                          | what it held                        |
/// | A     | another text                       | A with that text, always            |
/// | A     | emptied                            | none if it held A and A is open,    |
/// |       |                                    | else what it held                   |
/// | any   | a new address                      | the new address                     |
/// | any   | a new address, then the field is   | what it held                        |
/// |       | hidden by its condition            |                                     |
///
/// While the items are hidden or gone, nothing the writer is answered, by the save or by
/// the form drawn again with an error, differs by which of the two it is or by what the
/// comment holds.
#[test]
fn a_link_is_saved_right_whatever_the_edit_form_showed_and_the_comment_holds() {
    run_test(async {
        let app = shared_app().await;
        // At once, each with an account, a comment and items of its own: half the time
        // is spent waiting for the database.
        let (own, own_shown, moderation, moderation_shown) = tokio::join!(
            every_case(app, "comment_edit", false),
            every_case(app, "comment_edit", true),
            every_case(app, "comment_edit_form", false),
            every_case(app, "comment_edit_form", true),
        );
        let wrong = [own, own_shown, moderation, moderation_shown].concat();
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// The cases of the edit form `form` drawn with the link A `shown` or with none: what
/// went wrong in them.
async fn every_case(app: &TestApp, form: &str, shown: bool) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    // The link is asked for while there is no reason.
    let mut see = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                              "required": false, "cardinality": 1, "settings": {} });
    see["settings"]["visible_when"] = json!({ "field": "why", "equals": "" });
    let fields = [see, text("note", "Note"), text("why", "Why")];
    let types = app.state.content_types();
    types
        .replace(&s.comments, &s.comments, None, comment_settings(&fields))
        .await
        .expect("the condition");
    let other = host_of(app, &host_type(app, None).await, "bg11p10 other").await;
    let items = app.state.items();
    let open = async |status: i16| {
        s.publish(app, status).await;
        let status = serde_json::from_value(json!({ "status": status })).unwrap();
        items.update(other, status, &admin()).await.unwrap();
    };
    let a = s.link.clone();
    let b = json!({ "target_item": other, "title": "Newer" });
    let address = format!("/item/{}", s.shut);
    let fresh = "https://example.com/mine";
    let holding = |link: &Value| match link {
        Value::Null => json!({}),
        link => json!({ "see": link }),
    };
    let post = async |uri: &str, sent: String, pairs: &[(&str, &str)]| {
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", common::test_ip_for(&s.cookies))
            .body(Body::from(encoded(sent, pairs)))
            .unwrap();
        send(app, &s.cookies, request).await
    };

    let token = regex::Regex::new("<meta name=\"csrf-token\"[^>]*>").unwrap();

    // Every form is drawn first, and posted for each case: what the server keeps of
    // it stays as it was.
    let path = match form {
        "comment_edit" => format!("/comment/{}/edit", s.comment),
        _ => format!("/admin/content/comments/{}/edit", s.comment),
    };
    let mut cases = Vec::new();
    open(i16::from(shown)).await;
    for held in [&Value::Null, &a, &b] {
        // Shown none: there was none, or the one there is was hidden.
        s.hold(app, holding(if shown { &a } else { held })).await;
        let html = page(app, &s.cookies, &path).await;
        assert_eq!(html.contains(&s.shut.to_string()), shown, "{html}");
        assert!(!html.contains(&other.to_string()), "{html}");
        let drawn = common::form_fields(&html, form);
        for posted in ["untouched", "text", "emptied", "new", "condition"] {
            cases.push((held, posted, drawn.clone()));
        }
    }

    let mut wrong = Vec::new();
    // What a writer who may open neither item was answered, by what they did.
    let mut told: Vec<(String, String, [String; 2])> = Vec::new();
    let long = "x".repeat(400);
    // Those of the last page: a session forgets the oldest.
    let mut tokens: Vec<String> = Vec::new();
    // An item the form did not show is named by no answer.
    let names = [
        (s.shut.to_string(), "Merger with Acme"),
        (other.to_string(), "Newer"),
    ];
    let named = |html: &str, shown: bool| {
        let mut unshown = names.iter().skip(usize::from(shown));
        unshown.any(|(id, title)| html.contains(id) || html.contains(title))
    };
    for now in ["open", "hidden", "gone"] {
        match now {
            "open" => open(1).await,
            "hidden" => open(0).await,
            _ => {
                for id in [s.shut, other] {
                    assert!(items.delete(id, &admin()).await.unwrap());
                }
            }
        }
        for (held, posted, fields) in &cases {
            let drawn = if shown {
                (address.as_str(), "Merger with Acme")
            } else {
                ("", "")
            };
            let (see, title, tab) = match (*posted, shown) {
                ("untouched", _) => (drawn.0, drawn.1, false),
                ("text", _) => (drawn.0, "Another text", !shown),
                ("emptied", _) => ("", "", !shown),
                _ => (fresh, "Mine", false),
            };
            let why = if *posted == "condition" { "hide" } else { "" };
            let mut pairs = vec![
                ("body", "said"),
                ("note", "n"),
                ("why", why),
                ("see", see),
                ("see_title", title),
                ("status", "1"),
            ];
            if tab {
                pairs.push(("see_new_tab", "1"));
            }
            let expected = match (*posted, shown) {
                ("text", true) => &json!({ "target_item": s.shut, "title": "Another text" }),
                ("emptied", true) if now == "open" && **held == a => &Value::Null,
                ("new", _) => &json!({ "uri": fresh, "title": "Mine" }),
                _ => *held,
            };

            let case = format!("{form}, shown {shown}, {posted}");
            s.hold(app, holding(held)).await;
            if tokens.is_empty() {
                tokens = tokens_in(&page(app, &s.cookies, &path).await);
            }
            let mut told_again = String::new();
            if now != "open" {
                let mut refused = pairs.clone();
                refused.push(("subject", &long));
                let sent = renewed(fields, &tokens.pop().expect("a token"));
                let html = post(&path, sent, &refused).await.html;
                assert!(common::form_in(&html, form).is_some(), "{html}");
                if named(&html, shown) {
                    wrong.push(format!("{case}, holds {held}, {now}: drawn again: {html}"));
                }
                tokens = tokens_in(&html);
                told_again = token.replace(&settled(&html, &[]), "").into_owned();
            }
            let sent = renewed(fields, &tokens.pop().expect("a token"));
            let answer = post(&path, sent, &pairs).await;
            if named(&format!("{} {}", answer.location, answer.html), shown) {
                wrong.push(format!("{case}, holds {held}, {now}: {}", answer.location));
            }
            let after = s.fields(app).await;
            if answer.status != StatusCode::SEE_OTHER
                || after["note"] != json!("n")
                || after["see"] != *expected
            {
                wrong.push(format!(
                    "{case}, holds {held}, {now}: {} {after}",
                    answer.status
                ));
            }
            if now != "open" {
                let saved = format!("{} {} {}", answer.status, answer.location, answer.html);
                let answers = [told_again, saved];
                match told.iter().find(|(like, ..)| *like == case) {
                    None => told.push((case, format!("{held}, {now}"), answers)),
                    Some((_, first, like)) if *like != answers => {
                        let lines = answers.iter().flat_map(|a| a.lines());
                        let mut like = like.iter().flat_map(|a| a.lines());
                        let line = lines.zip(&mut like).find(|(line, like)| line != like);
                        wrong.push(format!(
                            "{case}: {held}, {now} is not answered as {first}: {line:?}"
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    wrong
}

/// An edit form posted again, with a token that is still good, is compared with what it
/// showed when it was drawn: the link it showed is never stored as an address, whatever
/// was saved in between and whether its item is still open to the writer. Posted as it
/// is, with the token its first save spent, it is refused.
#[test]
fn an_edit_form_posted_again_stores_no_address_for_the_link_it_showed() {
    run_test(async {
        let app = shared_app().await;
        let (own, moderation) = tokio::join!(
            posted_again(app, "comment_edit"),
            posted_again(app, "comment_edit_form"),
        );
        let wrong = [own, moderation].concat();
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// What the edit form `form` stores wrongly when it is posted again.
async fn posted_again(app: &TestApp, form: &str) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    let path = match form {
        "comment_edit" => format!("/comment/{}/edit", s.comment),
        _ => format!("/admin/content/comments/{}/edit", s.comment),
    };
    let address = format!("/item/{}", s.shut);
    let shown = (address.as_str(), "Merger with Acme");
    let text = (address.as_str(), "Another text");
    let mine = ("https://example.com/mine", "Mine");
    let none = ("", "");
    let my_link = json!({ "uri": mine.0, "title": mine.1 });
    let renamed = json!({ "target_item": s.shut, "title": text.1 });
    let mut wrong = Vec::new();
    let post = async |sent: &str, (see, title): (&str, &str)| {
        let pairs = [
            ("body", "said"),
            ("see", see),
            ("see_title", title),
            ("status", "1"),
        ];
        let request = Request::post(&path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", common::test_ip_for(&s.cookies))
            .body(Body::from(encoded(sent.to_string(), &pairs)))
            .unwrap();
        let status = send(app, &s.cookies, request).await.status;
        (status, s.fields(app).await["see"].clone())
    };
    for later in [1, 0] {
        for (first, then, expected) in [
            (mine, shown, &my_link),
            (none, shown, &Value::Null),
            (text, shown, &renamed),
            (mine, text, &renamed),
            (none, text, &renamed),
        ] {
            s.publish(app, 1).await;
            s.hold(app, json!({ "see": s.link })).await;
            let html = page(app, &s.cookies, &path).await;
            let drawn = common::form_fields(&html, form);
            assert_eq!(post(&drawn, first).await.0, StatusCode::SEE_OTHER);
            s.publish(app, later).await;
            let spent = post(&drawn, then).await.0;
            assert_eq!(spent, StatusCode::BAD_REQUEST, "{form}");
            let html = page(app, &s.cookies, &path).await;
            let again = renewed(&drawn, &tokens_in(&html)[0]);
            let (status, now) = post(&again, then).await;
            if status != StatusCode::SEE_OTHER || now != *expected {
                wrong.push(format!(
                    "{form}, {later}, {first:?} then {then:?}: {status} {now}"
                ));
            }
        }
    }
    wrong
}

/// What an edit form showed counts for its own comment alone: posted to another one, it
/// changes no field there, so no link to an item hidden or gone gets there.
#[test]
fn an_edit_form_posted_to_another_comment_gives_it_no_link() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        let host: Uuid = sqlx::query_scalar("SELECT host_id FROM item WHERE id = $1")
            .bind(s.comment)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let other = Linked {
            comments: s.comments.clone(),
            cookies: s.cookies.clone(),
            link: s.link.clone(),
            comment: common::comments::Seed::new(host, s.who, "other")
                .store(&app.db)
                .await,
            ..s
        };
        let address = format!("/item/{}", s.shut);
        s.hold(app, json!({ "see": s.link })).await;
        s.publish(app, 1).await;
        let mut forms = Vec::new();
        for (before, after, form) in [
            ("/comment", "edit", "comment_edit"),
            ("/admin/content/comments", "edit", "comment_edit_form"),
        ] {
            let html = page(app, &s.cookies, &format!("{before}/{}/{after}", s.comment)).await;
            assert!(html.contains(&s.shut.to_string()), "{html}");
            let to = format!("{before}/{}/{after}", other.comment);
            forms.push((to, form, common::form_fields(&html, form)));
        }
        let mut wrong = Vec::new();
        for now in ["hidden", "gone"] {
            if now == "hidden" {
                s.publish(app, 0).await;
            } else {
                let gone = app.state.items().delete(s.shut, &admin()).await.unwrap();
                assert!(gone);
            }
            for (to, form, drawn) in &forms {
                other.hold(app, json!({})).await;
                let html = page(app, &s.cookies, to).await;
                let sent = renewed(drawn, &tokens_in(&html)[0]);
                let pairs = [
                    ("body", "again"),
                    ("see", address.as_str()),
                    ("see_title", "Another text"),
                    ("status", "1"),
                ];
                let request = Request::post(to)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                    .body(Body::from(encoded(sent, &pairs)))
                    .unwrap();
                let status = send(app, &s.cookies, request).await.status;
                let holds = other.fields(app).await;
                if status != StatusCode::SEE_OTHER
                    || holds["body"]["value"] != json!("again")
                    || holds.get("see").is_some()
                {
                    wrong.push(format!("{form}, {now}: {status} {holds}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// No answer to a save says that a comment holds a link its writer may not open: the
/// rules across fields judge what the writer sees, and the link sent as it is stored is
/// a guess like any other. A comment such a rule would refuse as it is stays editable.
#[test]
fn no_answer_to_a_save_tells_of_a_hidden_link() {
    use trovato_kernel::content::field_limits::FieldLimits;
    run_test(async {
        let app = shared_app().await;
        let rules = json!([
            { "at_least_one": ["note", "see"] },
            { "required_when": { "field": "why",
                                 "when": { "field": "see", "not_empty": true } } },
        ]);
        let s = Linked::new(app, rules, &[]).await;
        let raw = common::tool_token(app, s.who).await;
        let uri = format!("/api/v1/comment/{}", s.comment);
        let edit = format!("/comment/{}/edit", s.comment);
        let item = format!("/item/{}/edit", s.comment);
        // The comment holds `held`, with the hidden link and without it: what each
        // door answers to `sent`.
        let answers = async |s: &Linked, door: &str, held: &Value, sent: &Value| {
            let mut told = Vec::new();
            for with in [true, false] {
                let mut held = held.clone();
                if with {
                    held["see"] = s.link.clone();
                }
                s.hold(app, held).await;
                let mut sent = sent.clone();
                let status = match door {
                    "the API" => {
                        let change = json!({ "fields": sent });
                        let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                        answer.status
                    }
                    "the form" => {
                        let text = |name: &str| sent[name].as_str().unwrap_or_default().to_string();
                        let (note, why) = (text("note"), text("why"));
                        let pairs = [("body", "said"), ("note", &note), ("why", &why)];
                        let answer =
                            submit(app, &s.cookies, &edit, "comment_edit", &edit, &pairs).await;
                        answer.status
                    }
                    "the item route" => {
                        sent["body"] = json!({ "value": "said", "format": "plain_text" });
                        let change = json!({ "fields": sent });
                        let answer = send_json(app, &s.cookies, "POST", &item, &change).await;
                        answer.status
                    }
                    _ => {
                        sent["body"] = json!({ "value": "said", "format": "plain_text" });
                        let input = json!({ "id": s.comment, "fields": sent });
                        common::call_tool(app, &raw, "item_update", input).await.0
                    }
                };
                if with && sent.get("see").is_none() {
                    assert_eq!(s.fields(app).await["see"], s.link, "{door}: {sent}");
                }
                told.push(status);
            }
            told
        };
        let mut told = Vec::new();
        for door in ["the API", "the form", "the tool", "the item route"] {
            for (held, sent, saves) in [
                // The last value the writer sees goes.
                (
                    json!({ "note": "a" }),
                    json!({ "note": null, "why": "b" }),
                    false,
                ),
                // Nothing to give a reason for, as far as they see.
                (
                    json!({ "note": "a", "why": "b" }),
                    json!({ "note": "a", "why": null }),
                    true,
                ),
            ] {
                let two = answers(&s, door, &held, &sent).await;
                let saved = |s: &StatusCode| *s == StatusCode::OK || *s == StatusCode::SEE_OTHER;
                if two[0] != two[1] || saved(&two[0]) != saves {
                    told.push(format!("{door}, {held} to {sent}: {two:?}"));
                }
            }
            // Refused by a rule as it stands: it is saved for another field's change.
            let two = answers(&s, door, &json!({}), &json!({ "why": "c" })).await;
            if two[0] != two[1] {
                told.push(format!("{door}, a reason alone: {two:?}"));
            }
        }
        s.hold(app, json!({ "see": s.link })).await;
        let answer = send_json(app, &s.cookies, "PUT", &uri, &json!({ "body": "more" })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);

        // The link itself, sent as a guess: judged as a new one, there or not, and
        // also when its item is gone, which a new link may not name.
        let gone = json!({ "target_item": Uuid::now_v7(), "title": "Gone" });
        for link in [s.link.clone(), gone] {
            let guessed = Linked {
                link,
                comments: s.comments.clone(),
                cookies: s.cookies.clone(),
                ..s
            };
            for (held, sent) in [
                (json!({ "note": "a" }), json!({ "note": null, "why": "b" })),
                (json!({ "note": "a", "why": "b" }), json!({ "why": null })),
                (json!({ "note": "a" }), json!({ "why": "c" })),
            ] {
                let mut sent = sent;
                sent["see"] = guessed.link.clone();
                for door in ["the API", "the tool", "the item route"] {
                    let two = answers(&guessed, door, &held, &sent).await;
                    if two[0] != two[1] {
                        told.push(format!("{door}, guess {held} to {sent}: {two:?}"));
                    }
                }
            }
        }

        // Who may see the field and not change it.
        let fixed = FieldLimits {
            view: false,
            edit: true,
        };
        app.state
            .content_types()
            .set_field_limits(&s.comments, &[("see".to_string(), fixed)])
            .await
            .expect("limit the field");
        let guess = json!({ "note": "a", "see": s.link });
        for door in ["the tool", "the item route"] {
            let two = answers(&s, door, &json!({ "note": "a" }), &guess).await;
            if two[0] != two[1] {
                told.push(format!("{door}, a guess: {two:?}"));
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// An empty value for a link the writer is not shown says nothing, whether one is
/// stored or not, and in whichever way it is written: every door saves the rest, and
/// the hidden link stays. A new comment may have one too.
#[test]
fn an_empty_link_is_answered_alike_with_a_hidden_link_and_without() {
    run_test(async {
        let app = shared_app().await;
        let (free, required) = tokio::join!(empty_links(app, false), empty_links(app, true));
        let told = [free, required].concat();
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// Where an empty value for a link that is `required` or not is answered wrongly.
async fn empty_links(app: &TestApp, required: bool) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    let raw = common::tool_token(app, s.who).await;
    let uri = format!("/api/v1/comment/{}", s.comment);
    let own = format!("/comment/{}/edit", s.comment);
    let moderate = format!("/admin/content/comments/{}/edit", s.comment);
    let empties = [
        json!(null),
        json!(""),
        json!({}),
        json!([]),
        json!({ "uri": " " }),
    ];
    let mut told = Vec::new();
    let types = app.state.content_types();
    let done = types.update_field(&s.comments, "see", "See", required, 1);
    done.await.expect("required or not");
    // The forms have one way to leave a field empty.
    let sent = empties
        .iter()
        .flat_map(|see| [("the API", see), ("the tool", see)])
        .chain([
            ("the form", &empties[1]),
            ("the moderation form", &empties[1]),
        ]);
    for (door, see) in sent {
        let mut two = Vec::new();
        for held in [json!({ "see": s.link }), json!({})] {
            s.hold(app, held.clone()).await;
            let status = match door {
                "the API" => {
                    let change = json!({ "fields": { "see": see, "note": "n" } });
                    let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                    answer.status
                }
                "the tool" => {
                    let body = json!({ "value": "said", "format": "plain_text" });
                    let fields = json!({ "body": body, "see": see, "note": "n" });
                    let input = json!({ "id": s.comment, "fields": fields });
                    common::call_tool(app, &raw, "item_update", input).await.0
                }
                _ => {
                    let (at, form) = match door {
                        "the form" => (&own, "comment_edit"),
                        _ => (&moderate, "comment_edit_form"),
                    };
                    let pairs = [
                        ("body", "said"),
                        ("note", "n"),
                        ("see", ""),
                        ("see_title", ""),
                        ("status", "1"),
                    ];
                    submit(app, &s.cookies, at, form, at, &pairs).await.status
                }
            };
            let now = s.fields(app).await;
            let saved = now["note"] == json!("n") && now.get("see") == held.get("see");
            two.push((status, saved));
        }
        if two[0] != two[1] || !two[0].1 {
            told.push(format!("{door}, required {required}, {see}: {two:?}"));
        }
    }
    // A new comment is asked for a field that has to be filled in.
    let host: Uuid = sqlx::query_scalar("SELECT host_id FROM item WHERE id = $1")
        .bind(s.comment)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let new = format!("/api/v1/item/{host}/comments");
    for see in &empties {
        let sent = json!({ "body": "new", "fields": { "see": see } });
        let answer = send_json(app, &s.cookies, "POST", &new, &sent).await;
        if answer.status.is_success() == required {
            told.push(format!(
                "new, required {required}, {see}: {}",
                answer.status
            ));
        }
    }
    told
}

/// A link somebody else stores while a save waits for the comment stays, unless the
/// save has a link of its own there: when its writer was shown none, and when they
/// cleared the one they saw, left it out or sent it as it was.
#[test]
fn a_save_keeps_the_link_another_stores_meanwhile() {
    run_test(async {
        let app = shared_app().await;
        let (hidden, none, open) = tokio::join!(
            saved_meanwhile(app, true, 0),
            saved_meanwhile(app, false, 0),
            saved_meanwhile(app, true, 1),
        );
        let lost = [hidden, none, open].concat();
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// Where a link stored while a save waited is lost, the comment holding one or not, to an
/// item of `status`.
async fn saved_meanwhile(app: &TestApp, holds: bool, status: i16) -> Vec<String> {
    let more = ["administer comments", "access administration"];
    let s = Linked::new(app, json!([]), &more).await;
    let raw = common::tool_token(app, s.who).await;
    let uri = format!("/api/v1/comment/{}", s.comment);
    let own = format!("/comment/{}/edit", s.comment);
    let moderate = format!("/admin/content/comments/{}/edit", s.comment);
    let newer = json!({ "uri": "https://example.com/", "title": "Newer" });
    let mine = json!({ "uri": "https://example.com/mine", "title": "Mine" });
    let body = json!({ "value": "said", "format": "plain_text" });
    let mut lost = Vec::new();
    let held = if holds {
        json!({ "see": s.link })
    } else {
        json!({})
    };
    s.publish(app, status).await;
    let mut sends = vec![None, Some(json!(null)), Some(mine.clone())];
    if status == 1 {
        sends.push(Some(s.link.clone()));
    }
    for door in ["the API", "the tool", "own", "moderation"] {
        for see in &sends {
            // A form always sends its field.
            if see.is_none() && ["own", "moderation"].contains(&door) {
                continue;
            }
            s.hold(app, held.clone()).await;
            let save = async {
                let mut fields = json!({ "note": "n" });
                if let Some(see) = see {
                    fields["see"] = see.clone();
                }
                match door {
                    "the API" => {
                        let change = json!({ "fields": fields });
                        let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                        answer.status
                    }
                    "the tool" => {
                        fields["body"] = body.clone();
                        let input = json!({ "id": s.comment, "fields": fields });
                        common::call_tool(app, &raw, "item_update", input).await.0
                    }
                    _ => {
                        let (at, form) = match door {
                            "own" => (&own, "comment_edit"),
                            _ => (&moderate, "comment_edit_form"),
                        };
                        let see = fields["see"].clone();
                        let address = match see["target_item"].as_str() {
                            Some(id) => format!("/item/{id}"),
                            None => see["uri"].as_str().unwrap_or_default().to_string(),
                        };
                        let pairs = [
                            ("body", "said"),
                            ("note", "n"),
                            ("see", &address),
                            ("see_title", see["title"].as_str().unwrap_or_default()),
                            ("status", "1"),
                        ];
                        submit(app, &s.cookies, at, form, at, &pairs).await.status
                    }
                }
            };
            let answer = s.meanwhile(app, json!({ "see": newer }), save).await;
            let now = s.fields(app).await;
            let expected = if see.as_ref() == Some(&mine) {
                &mine
            } else {
                &newer
            };
            if now["see"] != *expected || now["note"] != json!("n") {
                lost.push(format!("{door}, {status}, {held}, {see:?}: {answer} {now}"));
            }
        }
    }
    lost
}

/// The rules across fields say nothing of a link stored while the save waited, which
/// its writer may not be allowed to see.
#[test]
fn a_rule_says_nothing_of_a_link_stored_meanwhile() {
    run_test(async {
        let app = shared_app().await;
        let rules = json!([{ "required_when": {
            "field": "why", "when": { "field": "see", "not_empty": true } } }]);
        let s = Linked::new(app, rules, &[]).await;
        let raw = common::tool_token(app, s.who).await;
        let uri = format!("/api/v1/comment/{}", s.comment);
        let mut told = Vec::new();
        for door in ["the API", "the tool", "the form"] {
            // The save takes away what the rule asks for with a link.
            s.hold(app, json!({ "note": "a", "why": "b" })).await;
            let save = async {
                match door {
                    "the API" => {
                        let change = json!({ "fields": { "why": null } });
                        let answer = send_json(app, &s.cookies, "PUT", &uri, &change).await;
                        answer.status
                    }
                    "the tool" => {
                        let body = json!({ "value": "said", "format": "plain_text" });
                        let fields = json!({ "body": body, "note": "a" });
                        let input = json!({ "id": s.comment, "fields": fields });
                        common::call_tool(app, &raw, "item_update", input).await.0
                    }
                    _ => {
                        let at = format!("/comment/{}/edit", s.comment);
                        let pairs = [("body", "said"), ("note", "a"), ("why", "")];
                        submit(app, &s.cookies, &at, "comment_edit", &at, &pairs)
                            .await
                            .status
                    }
                }
            };
            let status = s.meanwhile(app, json!({ "see": s.link }), save).await;
            let now = s.fields(app).await;
            let saved = [StatusCode::OK, StatusCode::SEE_OTHER].contains(&status);
            if !saved || now["see"] != s.link || now["why"] == json!("b") {
                told.push(format!("{door}: {status} {now}"));
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// A link its writer saw when they opened the form, or read the comment, is still the
/// same link when they save it untouched after its item was hidden from them, never the
/// item's address, which everybody would be shown. Also when the form came back with an
/// error, and when they change the link's text alone. An address typed where the form
/// showed no link is a new one, whether a link is there or not.
#[test]
fn a_link_hidden_after_the_form_was_drawn_stays_a_link_to_the_item() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        let raw = common::tool_token(app, s.who).await;
        let uri = format!("/api/v1/comment/{}", s.comment);
        let own = format!("/comment/{}/edit", s.comment);
        let moderate = format!("/admin/content/comments/{}/edit", s.comment);
        let address = format!("/item/{}", s.shut);
        let long = "x".repeat(400);
        let mut lost = Vec::new();
        for (at, form) in [(&own, "comment_edit"), (&moderate, "comment_edit_form")] {
            let post = async |html: &str, title: &str, subject: &str| {
                let pairs = [
                    ("body", "again"),
                    ("subject", subject),
                    ("see", &address),
                    ("see_title", title),
                    ("status", "1"),
                ];
                let request = Request::post(at)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                    .body(Body::from(encoded(common::form_fields(html, form), &pairs)))
                    .unwrap();
                send(app, &s.cookies, request).await
            };
            for (title, refused) in [
                ("Merger with Acme", false),
                ("Merger with Acme", true),
                ("Another text", false),
            ] {
                s.publish(app, 1).await;
                s.hold(app, json!({ "see": s.link })).await;
                let mut html = page(app, &s.cookies, at).await;
                assert!(html.contains(&s.shut.to_string()), "{html}");
                s.publish(app, 0).await;
                if refused {
                    html = post(&html, title, &long).await.html;
                    assert!(common::form_in(&html, form).is_some(), "{html}");
                }
                let status = post(&html, title, "").await.status;
                let now = s.fields(app).await;
                let expected = json!({ "target_item": s.shut, "title": title });
                if status != StatusCode::SEE_OTHER || now["see"] != expected {
                    lost.push(format!(
                        "{form}, {title}, refused {refused}: {status} {now}"
                    ));
                }
            }
            // Typed, and shown nothing.
            let mut two = Vec::new();
            for held in [json!({ "see": s.link }), json!({})] {
                s.hold(app, held).await;
                let html = page(app, &s.cookies, at).await;
                let status = post(&html, "Merger with Acme", "").await.status;
                two.push((status, s.fields(app).await));
            }
            if two[0] != two[1] || two[0].1["see"]["uri"] != json!(address) {
                lost.push(format!("{form}, typed: {two:?}"));
            }
        }
        // A client sends back what it read.
        for door in ["the API", "the tool"] {
            s.publish(app, 1).await;
            s.hold(app, json!({ "see": s.link })).await;
            let mut fields = if door == "the API" {
                let answer = get(app, &s.cookies, &uri).await;
                let read: Value = serde_json::from_str(&answer.html).expect("a comment");
                json!({ "see": read["fields"]["see"] })
            } else {
                let input = json!({ "id": s.comment });
                let read = common::call_tool(app, &raw, "item_get", input).await.1;
                let read = read.get("output").unwrap_or(&read);
                json!({ "body": read["fields"]["body"], "see": read["fields"]["see"] })
            };
            assert_eq!(fields["see"], s.link, "{door}");
            s.publish(app, 0).await;
            fields["note"] = json!("n");
            let status = if door == "the API" {
                let change = json!({ "fields": fields });
                send_json(app, &s.cookies, "PUT", &uri, &change)
                    .await
                    .status
            } else {
                let input = json!({ "id": s.comment, "fields": fields });
                common::call_tool(app, &raw, "item_update", input).await.0
            };
            let now = s.fields(app).await;
            if status != StatusCode::OK || now["see"] != s.link || now["note"] != json!("n") {
                lost.push(format!("{door}: {status} {now}"));
            }
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// A text in a format its editor may not use is shown and not offered, on the form
/// drawn again with an error as on the first.
#[test]
fn a_locked_text_stays_on_a_form_drawn_again() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let mut s = Linked::new(app, json!([]), &more).await;
        let note = json!({ "field_name": "note", "field_type": "TextLong", "label": "Note",
                           "required": false, "cardinality": 1, "settings": {} });
        s.comments = comment_type(app, &[note]).await;
        let told = "This field is in a text format you may not use";
        let locked = json!({ "value": "Set in stone", "format": "full_html" });
        let long = "x".repeat(400);
        let pairs = [
            ("subject", long.as_str()),
            ("body", "said"),
            ("status", "1"),
        ];
        let mut lost = Vec::new();
        for (at, form) in [
            (format!("/comment/{}/edit", s.comment), "comment_edit"),
            (
                format!("/admin/content/comments/{}/edit", s.comment),
                "comment_edit_form",
            ),
        ] {
            s.hold(app, json!({ "note": locked })).await;
            let html = page(app, &s.cookies, &at).await;
            assert!(
                html.contains(told) && html.contains("Set in stone"),
                "{html}"
            );
            let again = submit(app, &s.cookies, &at, form, &at, &pairs).await.html;
            assert!(common::form_in(&again, form).is_some(), "{again}");
            if !again.contains(told) || !again.contains("Set in stone") {
                lost.push(form);
            }
        }
        assert!(lost.is_empty(), "{lost:?}");
    });
}

/// Which links were withheld from a form is known only from its saved state. When the
/// first read of it fails, the save changes no field, whatever a later read says, and
/// a form drawn again with an error offers none to fill in.
#[test]
fn a_form_whose_state_was_not_read_clears_no_link() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        let own = format!("/comment/{}/edit", s.comment);
        let moderate = format!("/admin/content/comments/{}/edit", s.comment);
        // A policy hides the state of one form from the first read of it, on the one
        // table every copy of this test has.
        common::hold_across_processes(&app.db, "comment_fields_test form state").await;
        let name = format!("p10_{}", Uuid::now_v7().simple());
        let run = async |sql: String| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .unwrap();
        };
        let (pool, made) = (app.db.clone(), name.clone());
        common::defer_cleanup(move || async move {
            let sql = format!(
                "ALTER TABLE form_state_cache NO FORCE ROW LEVEL SECURITY; \
                 ALTER TABLE form_state_cache DISABLE ROW LEVEL SECURITY; \
                 DROP POLICY IF EXISTS {made} ON form_state_cache; \
                 DROP POLICY IF EXISTS {made}_all ON form_state_cache; \
                 DROP SEQUENCE IF EXISTS {made}"
            );
            let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&pool).await;
        });
        run(format!(
            "CREATE SEQUENCE {name}; \
             CREATE POLICY {name}_all ON form_state_cache USING (true) WITH CHECK (true); \
             ALTER TABLE form_state_cache ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE form_state_cache FORCE ROW LEVEL SECURITY"
        ))
        .await;
        let hide_once = async |html: &str, form: &str| {
            let sent = common::form_fields(html, form);
            let id = sent
                .split('&')
                .find_map(|pair| pair.strip_prefix("_form_build_id="))
                .expect("a build id");
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
            );
            run(format!(
                "DROP POLICY IF EXISTS {name} ON form_state_cache; \
                 ALTER SEQUENCE {name} RESTART; \
                 CREATE POLICY {name} ON form_state_cache AS RESTRICTIVE FOR SELECT \
                 USING (CASE WHEN form_build_id = '{id}' THEN nextval('{name}') > 1 ELSE true END)"
            ))
            .await;
        };
        let post = async |uri: &str, form: &str, html: &str, pairs: &[(&str, &str)]| {
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                .body(Body::from(encoded(common::form_fields(html, form), pairs)))
                .unwrap();
            send(app, &s.cookies, request).await
        };
        // How often the hidden state was asked for: the first time it was not there.
        let reads = async || -> i64 {
            let sql = format!("SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM {name}");
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let pairs = [
            ("body", "again"),
            ("see", ""),
            ("see_title", ""),
            ("status", "1"),
        ];
        let long = "x".repeat(400);
        let mut wrong = pairs.to_vec();
        wrong.push(("subject", &long));
        let mut lost = Vec::new();
        for (uri, form) in [(&own, "comment_edit"), (&moderate, "comment_edit_form")] {
            for refused in [0, 2] {
                s.publish(app, 0).await;
                s.hold(app, json!({ "see": s.link })).await;
                let mut html = page(app, &s.cookies, uri).await;
                s.publish(app, 1).await;
                hide_once(&html, form).await;
                assert_eq!(reads().await, 0);
                for _ in 0..refused {
                    html = post(uri, form, &html, &wrong).await.html;
                    assert!(reads().await > 1, "{form}: hidden once, and read after");
                    assert!(common::form_in(&html, form).is_some(), "{html}");
                    let see = html.split("name=\"see\"").nth(1);
                    let see = see.and_then(|rest| rest.split('>').next());
                    if !see.is_some_and(|input| input.contains("disabled")) {
                        lost.push(format!("{form} does not show the field alone: {see:?}"));
                    }
                }
                let answer = post(uri, form, &html, &pairs).await;
                assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
                assert!(reads().await > 1, "{form}: hidden once, and read after");
                let now = s.fields(app).await;
                assert_eq!(now["body"]["value"], json!("again"));
                if now["see"] != s.link {
                    lost.push(format!("{form}, refused {refused}: {now}"));
                }
            }
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

/// A comment's link leads to what a link of content does: not to a profile, a comment or
/// a menu link, each answered as an id of nothing, and to a tag. An address typed on the
/// form stays one, and names nobody. A link to a profile that is stored all the same is
/// shown to nobody who may not open the profile.
#[test]
fn a_comments_link_to_a_profile_is_answered_as_contents_is() {
    run_test(async {
        let app = shared_app().await;
        let see = json!({ "field_name": "see", "field_type": "Link", "label": "See",
                          "required": false, "cardinality": 1, "settings": {} });
        let comments = comment_type(app, std::slice::from_ref(&see)).await;
        let host_name = host_type(app, Some(&comments)).await;
        let settings = json!({ "fields": [see], "comment_mode": "open", "comment_type": comments });
        app.state
            .content_types()
            .replace(&host_name, &host_name, None, settings)
            .await
            .expect("a link on the content type too");
        let host = host_of(app, &host_name, "bg11p10 led").await;
        let mut held = COMMENTER.to_vec();
        held.push("edit any content");
        let (who, cookies) = account(app, "bg11p10-led", &held).await;
        let (other, _) = account(app, "bg11p10-named", &[]).await;
        let raw = common::tool_token(app, who).await;
        let comment = common::comments::Seed::new(host, who, "said")
            .store(&app.db)
            .await;
        sqlx::query("UPDATE item SET type = $2 WHERE id = $1")
            .bind(comment)
            .bind(&comments)
            .execute(&app.db)
            .await
            .unwrap();
        let profile = profile_of(app, other).await;
        let own = profile_of(app, who).await;
        let menu = format!("bg11p10-{}", suffix());
        common::defer_menu_cleanup(&app.db, &menu);
        let link = trovato_kernel::models::CreateMenuLink {
            menu_name: Some(menu),
            path: "/bg11p10".to_string(),
            title: "bg11p10-named link".to_string(),
            parent_id: None,
            weight: None,
            hidden: None,
            plugin: None,
            stage_id: None,
        };
        let link = trovato_kernel::models::MenuLink::create(&app.db, link)
            .await
            .expect("a menu link");
        let category = format!("bg11p10_l{}", suffix());
        sqlx::query("INSERT INTO category (id, label) VALUES ($1, 'Led')")
            .bind(&category)
            .execute(&app.db)
            .await
            .unwrap();
        let (pool, made) = (app.db.clone(), category.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE kind = 2 AND category_id = $1",
                "DELETE FROM category WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(&made).execute(&pool).await;
            }
        });
        let tag = Uuid::now_v7();
        common::tags::insert_tag(
            &app.db,
            common::tags::SeedTag::new(tag, &category, "bg11p10 led"),
        )
        .await;

        let thread = format!("/api/v1/item/{host}/comments");
        let one = format!("/api/v1/comment/{comment}");
        let ask = async |door: &str, target: Uuid| {
            let see = json!({ "see": { "target_item": target } });
            let (status, told) = match door {
                "written" => {
                    let new = json!({ "body": "another", "fields": see });
                    let answer = send_json(app, &cookies, "POST", &thread, &new).await;
                    (answer.status, answer.html)
                }
                "changed" => {
                    let change = json!({ "fields": see });
                    let answer = send_json(app, &cookies, "PUT", &one, &change).await;
                    (answer.status, answer.html)
                }
                _ => {
                    let id = if door == "content" { host } else { comment };
                    let mut input = json!({ "id": id, "fields": see });
                    if door == "the tool" {
                        input["fields"]["body"] =
                            json!({ "value": "said", "format": "plain_text" });
                    }
                    let (status, body) = common::call_tool(app, &raw, "item_update", input).await;
                    (status, body.to_string())
                }
            };
            let mut told: Value = serde_json::from_str(&told).expect("an answer in JSON");
            if let Some(answer) = told.as_object_mut() {
                answer.remove("request_id");
            }
            let told = told.to_string();
            (status, told.replace(&target.to_string(), "THE ITEM"))
        };
        for door in ["content", "the tool", "written", "changed"] {
            let nothing = ask(door, Uuid::now_v7()).await;
            assert!(nothing.0.is_client_error(), "{door}: {nothing:?}");
            assert!(
                nothing.1.contains("that a link can lead to"),
                "{door}: {nothing:?}"
            );
            for (what, target) in [
                ("another's profile", profile),
                ("their own profile", own),
                ("a comment", comment),
                ("a menu link", link.id),
            ] {
                assert_eq!(ask(door, target).await, nothing, "{door}: {what}");
            }
            let (status, told) = ask(door, tag).await;
            assert!(status.is_success(), "{door}, a tag: {status} {told}");
        }

        // The form takes an address, which the site leads to the account's page.
        let address = format!("/item/{profile}");
        let pairs = [("body", "typed"), ("see", address.as_str())];
        let answer = say(app, &cookies, host, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let kept = stored(app, host).await;
        let typed = kept
            .iter()
            .find(|c| c.1 == "typed" || c.2.to_string().contains("typed"));
        assert_eq!(
            typed.expect("the comment").2["see"],
            json!({ "uri": address })
        );
        let html = page(app, "", &format!("/item/{host}")).await;
        assert!(html.contains(&address), "{html}");
        assert!(!html.contains("bg11p10-named"), "{html}");

        // As a write past every check leaves it.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(comment)
            .bind(json!({ "see": { "target_item": profile, "title": "Ada of Acme" } }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(comment);
        for (viewer, uri) in [
            ("", format!("/item/{host}")),
            (cookies.as_str(), format!("/item/{host}")),
            ("", thread.clone()),
            (cookies.as_str(), format!("/comment/{comment}/edit")),
        ] {
            let html = page(app, viewer, &uri).await;
            assert!(html.contains("said"), "{uri}: {html}");
            for told in ["Ada of Acme", "bg11p10-named"] {
                assert!(!html.contains(told), "{uri} tells {told}: {html}");
            }
        }
    });
}

/// During an upgrade a form is drawn by one release and saved by the other. The state
/// the release before leaves says neither which comment a form is of nor which links it
/// showed: the text is saved, and no field changes, whatever the form holds.
#[test]
fn a_form_drawn_by_the_release_before_clears_no_link() {
    run_test(async {
        let app = shared_app().await;
        let more = ["administer comments", "access administration"];
        let s = Linked::new(app, json!([]), &more).await;
        s.publish(app, 1).await;
        // `a_form_whose_state_was_not_read_clears_no_link` counts who reads the table.
        common::hold_across_processes(&app.db, "comment_fields_test form state").await;
        let mut lost = Vec::new();
        for (uri, form) in [
            (format!("/comment/{}/edit", s.comment), "comment_edit"),
            (
                format!("/admin/content/comments/{}/edit", s.comment),
                "comment_edit_form",
            ),
        ] {
            for see in [None, Some("")] {
                s.hold(app, json!({ "see": s.link, "note": "first" })).await;
                let html = page(app, &s.cookies, &uri).await;
                let drawn = common::form_fields(&html, form);
                let before = sqlx::query(
                    "UPDATE form_state_cache \
                     SET state = state #- '{extra,comment}' #- '{extra,comment_links}' \
                     WHERE state -> 'extra' ? 'comment_links' \
                       AND strpos($1, '_form_build_id=' || form_build_id) > 0",
                )
                .bind(&drawn)
                .execute(&app.db)
                .await
                .unwrap();
                assert_eq!(before.rows_affected(), 1, "{drawn}");
                // A form of the release before has no box for a field.
                let drawn: Vec<&str> = drawn
                    .split('&')
                    .filter(|pair| {
                        see.is_some() || !(pair.starts_with("see") || pair.starts_with("note"))
                    })
                    .collect();
                let mut pairs = vec![("body", "again"), ("status", "1")];
                if let Some(see) = see {
                    pairs.extend([("see", see), ("see_title", ""), ("note", "")]);
                }
                let request = Request::post(&uri)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&s.cookies))
                    .body(Body::from(encoded(drawn.join("&"), &pairs)))
                    .unwrap();
                let answer = send(app, &s.cookies, request).await;
                assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
                let now = s.fields(app).await;
                assert_eq!(now["body"]["value"], json!("again"));
                if now["see"] != s.link || now["note"] != json!("first") {
                    lost.push(format!("{form}, {see:?}: {now}"));
                }
            }
        }
        assert!(lost.is_empty(), "{lost:#?}");
    });
}

impl Linked {
    /// Save the comment as an administrator, a version for each of `held`, and give
    /// the ids of all its versions.
    async fn saved(&self, app: &TestApp, held: &[Value]) -> Vec<Uuid> {
        self.hold(app, json!({})).await;
        for held in held {
            let mut fields = json!({ "body": { "value": "said", "format": "plain_text" } });
            for (name, value) in held.as_object().unwrap() {
                fields[name] = value.clone();
            }
            let change = serde_json::from_value(json!({ "fields": fields })).unwrap();
            let items = app.state.items();
            let saved = items.update(self.comment, change, &admin()).await;
            saved.expect("save").expect("the comment");
        }
        versions(app, self.comment).await
    }

    /// Whether `html` says anything of the link.
    fn told(&self, html: &str) -> bool {
        html.contains("Merger with Acme") || html.contains(&self.shut.to_string())
    }
}

/// An item's edit forms are not a comment's: both send it to its own, which hides a
/// link its editor may not follow, and a form, or its preview, posted to them writes
/// nothing.
#[test]
fn the_item_forms_send_a_comment_to_its_own() {
    run_test(async {
        let app = shared_app().await;
        let s = Linked::new(app, json!([]), EVERY_COMMENT).await;
        let held = json!({ "see": s.link, "note": "a" });
        s.saved(app, &[held]).await;
        let before = s.fields(app).await;
        let own = format!("/comment/{}/edit", s.comment);
        let mut wrong = Vec::new();
        for at in [
            format!("/item/{}/edit", s.comment),
            format!("/admin/content/{}/edit", s.comment),
        ] {
            let form = get(app, &s.cookies, &at).await;
            if s.told(&form.html) || form.status != StatusCode::SEE_OTHER || form.location != own {
                wrong.push(format!("{at}: {} to {}", form.status, form.location));
            }
            for more in [None, Some(("preview", "1"))] {
                let mut pairs = vec![("title", "Taken"), ("note", "b"), ("status", "1")];
                pairs.extend(more);
                let answer = submit(app, &s.cookies, &own, "comment_edit", &at, &pairs).await;
                if s.told(&answer.html)
                    || (answer.status, &answer.location) != (StatusCode::SEE_OTHER, &own)
                {
                    let (status, to) = (answer.status, answer.location);
                    wrong.push(format!("post to {at} with {more:?}: {status} to {to}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert_eq!(s.fields(app).await, before, "nothing was written");
        let html = page(app, &s.cookies, &own).await;
        assert!(!s.told(&html), "{html}");
    });
}

/// Two versions of a comment are compared without the links their reader may not
/// follow, in one of them, in both or in neither; who may open the item reads them.
#[test]
fn comparing_versions_of_a_comment_shows_no_hidden_link() {
    run_test(async {
        let app = shared_app().await;
        let s = Linked::new(app, json!([]), &["view revisions"]).await;
        let other = json!({ "target_item": s.shut, "title": "Merger with Acme, off" });
        let all = s
            .saved(
                app,
                &[
                    json!({ "see": s.link, "note": "first" }),
                    json!({ "see": other, "note": "second" }),
                    json!({ "see": null, "note": "third" }),
                ],
            )
            .await;
        let boss = administrator(app).await;
        let last = all.len() - 1;
        for (from, to) in [(last - 2, last - 1), (last - 1, last), (last - 2, last)] {
            let uri = format!(
                "/item/{}/revisions/compare?from={}&to={}",
                s.comment, all[from], all[to]
            );
            let html = page(app, &s.cookies, &uri).await;
            assert!(html.contains("first") || html.contains("third"), "{html}");
            assert!(!s.told(&html), "{html}");
            assert!(!html.contains(">See<"), "the field is not named: {html}");
            let html = page(app, &boss, &uri).await;
            assert!(s.told(&html), "{html}");
        }
    });
}

/// Each address of an item that a comment can enter, and the bulk actions, for one who
/// may do everything to a comment but open the item it links to: what each answers,
/// and none tells of the link.
#[test]
fn no_item_screen_tells_of_a_comments_hidden_link() {
    run_test(async {
        let app = shared_app().await;
        // Without it the translation screens answer nobody.
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        let s = Linked::new(app, json!([]), EVERY_COMMENT).await;
        let held = |note: &str| json!({ "see": s.link, "note": note });
        let all = s.saved(app, &[held("first"), held("second")]).await;
        let two = [all[all.len() - 2], all[all.len() - 1]];
        let mut told = Vec::new();
        let mut answers = Vec::new();
        for uri in item_pages(s.comment, two) {
            let answer = get(app, &s.cookies, &uri).await;
            if s.told(&answer.html) {
                told.push(format!("{uri}: {}", answer.html));
            }
            answers.push(answer.status.as_u16());
        }
        // In the order of `item_pages`: its page and its forms lead to the comment's own,
        // the pages of its versions, its delete and its clone form open, a comment has no
        // translations (one is removed by a post alone), and the API leads to the
        // comment's own resource.
        let expected = [
            [301, 303, 200, 200, 200, 200, 200, 200].as_slice(),
            &[303, 200, 200],
            &[404, 404, 405, 404, 404, 404, 404],
            &[301, 200, 404, 404],
        ];
        let edit = format!("/item/{}/edit", s.comment);
        let twice = json!([s.link, s.link]);
        for (change, answered) in [
            (json!({ "title": "Mine" }), 200),
            (json!({ "fields": { "note": "c" } }), 200),
            (json!({ "fields": { "see": s.link, "note": "d" } }), 200),
            (json!({ "fields": { "see": twice } }), 400),
            (
                json!({ "fields": { "see": { "title": "no address" } } }),
                400,
            ),
            (json!({ "status": 7 }), 409),
        ] {
            let answer = send_json(app, &s.cookies, "POST", &edit, &change).await;
            // What it sends back of what was sent is no news.
            let html = answer.html.replace(&change.to_string(), "");
            if s.told(&html) {
                told.push(format!("JSON {change}: {html}"));
            }
            assert_eq!(answer.status.as_u16(), answered, "{change}: {html}");
        }
        let revisions = format!("/item/{}/revisions", s.comment);
        let revert = format!("/item/{}/revert/{}", s.comment, two[0]);
        let answer = submit(
            app,
            &s.cookies,
            &revisions,
            "revision_revert_form",
            &revert,
            &[],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let clone = format!("/admin/content/{}/clone", s.comment);
        let answer = submit(app, &s.cookies, &clone, "clone_content_form", &clone, &[]).await;
        assert_eq!(answer.status, StatusCode::OK, "refused on the form");
        assert!(
            answer.html.contains("clone_content_form"),
            "{}",
            answer.html
        );
        if s.told(&answer.html) {
            told.push(format!("clone: {}", answer.html));
        }
        let id = s.comment.to_string();
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID.to_string();
        let bulk = "/admin/content/bulk";
        // The status and the delete are the comment's; it has no flags and no stage.
        for (action, leaves) in [
            ("unpublish", Some((0, 0, 0))),
            ("publish", Some((1, 0, 0))),
            ("promote", Some((1, 0, 0))),
            ("demote", Some((1, 0, 0))),
            ("sticky", Some((1, 0, 0))),
            ("unsticky", Some((1, 0, 0))),
            ("move_to_stage", Some((1, 0, 0))),
            ("delete", None),
        ] {
            let pairs = [("action", action), ("ids[]", &id), ("stage", &live)];
            let list = "/admin/content";
            let answer = submit(app, &s.cookies, list, "content_bulk_form", bulk, &pairs).await;
            let html = page(app, &s.cookies, &answer.location).await;
            // The list has the item itself, as content its administrators manage.
            if html.contains("Merger with Acme") {
                told.push(format!("{action}: {html}"));
            }
            let row: Option<(i16, i16, i16)> =
                sqlx::query_as("SELECT status, promote, sticky FROM item WHERE id = $1")
                    .bind(s.comment)
                    .fetch_optional(&app.db)
                    .await
                    .unwrap();
            assert_eq!(row, leaves, "{action}");
        }
        assert!(told.is_empty(), "{told:#?}");
        assert_eq!(answers, expected.concat());
    });
}
