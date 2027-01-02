#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Who may see and write a field of a comment (BG11 part 10): its page, a gather, an
//! export, a plugin, a tool and a refusal give a value to nobody it is limited from.
//!
//! Requires Postgres and Redis (the shared `TestApp`) and the fixture plugin
//! `test_comment_taps` (`./scripts/ci-build-plugins.sh`).

mod common;
#[path = "common/comment_fields.rs"]
mod fields;

use axum::http::StatusCode;
use common::{TestApp, defer_cleanup, run_test, shared_app};
use fields::*;
use serde_json::{Value, json};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// =============================================================================
// Plugins
// =============================================================================

const PLUGIN: &str = "test_comment_taps";

/// An app that runs the fixture plugin alone, which records each comment tap.
fn recording_app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let dir = DIR
            .get_or_init(|| {
                let dir = tempfile::tempdir().unwrap();
                let source = common::project_root().join("plugins").join(PLUGIN);
                let target = dir.path().join(PLUGIN);
                std::fs::create_dir_all(&target).unwrap();
                for file in [format!("{PLUGIN}.info.toml"), format!("{PLUGIN}.wasm")] {
                    std::fs::copy(source.join(&file), target.join(&file)).unwrap_or_else(|e| {
                        panic!("copy {file}: {e} (build it: ./scripts/ci-build-plugins.sh)")
                    });
                }
                dir
            })
            .path()
            .to_path_buf();
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::boot_with_plugins_enabled(
                &[PLUGIN],
                move |config| config.plugins_dirs = vec![dir],
            ))
        })
        .join()
        .expect("app init thread panicked")
    })
}

/// The three comment taps carry the fields under `fields`, with every key they
/// had before unchanged, and the fields of a comment without any are not
/// spoken of.
#[test]
fn the_comment_taps_carry_the_fields() {
    run_test(async {
        let app = recording_app();
        let comments = comment_type(app, &[rating(true), text("mood", "Mood")]).await;
        let limits = trovato_kernel::content::field_limits::FieldLimits {
            view: true,
            edit: false,
        };
        app.state
            .content_types()
            .set_field_limits(&comments, &[("mood".to_string(), limits)])
            .await
            .expect("limit the mood");
        let (_, cookies) = account(app, "bg11p10-taps", COMMENTER).await;
        for (comments, rated) in [(Some(comments.as_str()), true), (None, false)] {
            let host_name = host_type(app, comments).await;
            let host = host_of(app, &host_name, "bg11p10 taps").await;
            let uri = format!("/api/v1/item/{host}/comments");
            let mut payload = json!({ "body": "said" });
            if rated {
                payload["fields"] = json!({ "rating": 4 });
            }
            let answer = send_json(app, &cookies, "POST", &uri, &payload).await;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            let id: Uuid = answer.json()["id"].as_str().unwrap().parse().unwrap();
            let key = format!("plugin.{PLUGIN}.c.{}", id.simple());
            let (pool, owned) = (app.db.clone(), key.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(owned)
                    .execute(&pool)
                    .await;
            });
            if rated {
                payload["fields"] = json!({ "rating": 1 });
            }
            let one = format!("/api/v1/comment/{id}");
            let answer = send_json(app, &cookies, "PUT", &one, &payload).await;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            app.state
                .items()
                .delete_comment(id, &admin())
                .await
                .unwrap();

            let calls = match trovato_kernel::models::SiteConfig::get(&app.db, &key)
                .await
                .unwrap()
            {
                Some(Value::String(raw)) => serde_json::from_str(&raw).unwrap(),
                Some(Value::Array(calls)) => calls,
                other => panic!("nothing recorded: {other:?}"),
            };
            let taps: Vec<&str> = calls.iter().map(|c| c["tap"].as_str().unwrap()).collect();
            assert_eq!(taps, ["insert", "update", "delete"]);
            for (call, value) in calls.iter().zip([4, 1, 1]) {
                let payload = call["payload"].as_object().unwrap();
                let expected = rated.then(|| json!({ "rating": value }));
                assert_eq!(payload.get("fields"), expected.as_ref(), "{call}");
                // Those everybody is shown: not the one limited to some roles.
                let public = rated.then(|| json!({ "rating": value }));
                assert_eq!(payload.get("public_fields"), public.as_ref(), "{call}");
                let mut keys: Vec<&str> = payload
                    .keys()
                    .map(String::as_str)
                    .filter(|k| !["fields", "public_fields"].contains(k))
                    .collect();
                keys.sort_unstable();
                assert_eq!(
                    keys,
                    [
                        "author_id",
                        "body",
                        "body_format",
                        "changed",
                        "created",
                        "depth",
                        "id",
                        "item_id",
                        "parent_id",
                        "status",
                        "subject",
                        "tombstone"
                    ]
                );
                assert_eq!(payload["body"], "said");
            }
        }
    });
}

/// A field limited to a role is on no page and in no answer of another viewer,
/// whoever opened the page before them, and what they post for it is ignored.
#[test]
fn a_limited_field_is_kept_from_other_viewers() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let shared = [
            format!("/item/{}", s.host),
            format!("/api/v1/item/{}/comments", s.host),
            format!("/api/v1/comment/{}", s.comment),
        ];
        // Who may see it opens each first, so a page kept for them would show.
        for _ in 0..2 {
            for uri in &shared {
                let html = page(app, &s.reader.1, uri).await;
                assert!(html.contains(&s.word), "{uri}: {html}");
                for cookies in [&s.outsider.1, ""] {
                    let html = page(app, cookies, uri).await;
                    assert!(!html.contains(&s.word), "{uri}: {html}");
                    assert!(!html.contains("Mood"), "{uri}: {html}");
                }
            }
        }
        let reply = format!("/comment/reply/{}/{}", s.host, s.comment);
        assert!(page(app, &s.reader.1, &reply).await.contains(&s.word));
        let html = page(app, &s.outsider.1, &reply).await;
        assert!(!html.contains(&s.word) && !html.contains("mood"), "{html}");

        // What an outsider posts for it is ignored, by the form.
        let answer = say(
            app,
            &s.outsider.1,
            s.host,
            &[("body", "Me too"), ("mood", "forged")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let made = stored(app, s.host).await.pop().unwrap();
        assert_ne!(made.0, s.other);
        assert!(made.2.get("mood").is_none_or(Value::is_null), "{made:?}");
        // The value somebody else wrote stays through their edit of the rest.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(made.0)
            .bind(json!({ "mood": s.word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(made.0);
        let edit = format!("/comment/{}/edit", made.0);
        let html = page(app, &s.outsider.1, &edit).await;
        assert!(!html.contains(&s.word) && !html.contains("mood"), "{html}");
        let pairs = [("body", "Me neither"), ("mood", "forged")];
        let answer = submit(app, &s.outsider.1, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let one = format!("/api/v1/comment/{}", made.0);
        let change = json!({ "body": "Nor me" });
        let answer = send_json(app, &s.outsider.1, "PUT", &one, &change).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert!(!answer.html.contains(&s.word), "{}", answer.html);
        let change = json!({ "body": "Forged", "fields": { "mood": "forged" } });
        let answer = send_json(app, &s.outsider.1, "PUT", &one, &change).await;
        assert!(!answer.html.contains(&s.word), "{}", answer.html);
        let kept = stored(app, s.host).await.pop().unwrap().2;
        assert_eq!(kept["mood"], json!(s.word), "{kept}");
    });
}

/// A gather of comments gives no value of a limited field, and neither its
/// filters, its order, its total nor the values a filter offers say what it
/// holds, whether or not the gather names the comment type and whether it lists
/// the comments or joins them.
#[test]
fn a_gather_tells_nothing_of_a_limited_field() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let exposed = json!({ "field": "fields.mood", "operator": "contains", "value": null,
                              "exposed": true });
        for typed in [true, false] {
            let mut listed = json!({
                "base_table": "item", "kinds": ["comment"],
                "filters": [on_host, exposed],
                "sorts": [{ "field": "fields.mood", "direction": "desc" }]
            });
            if typed {
                listed["item_type"] = json!(s.comments);
            }
            let whole = gather(app, listed.clone()).await;
            listed["fields"] = json!([{ "field_name": "id" }, { "field_name": "fields.mood",
                                       "label": "mood" }]);
            let picked = gather(app, listed.clone()).await;
            for id in [&whole, &picked] {
                let run = format!("/api/v1/query/{id}/execute");
                let asked = format!("{run}?fields.mood={}", s.word);
                let html = page(app, &s.reader.1, &run).await;
                assert!(
                    html.contains(&s.word),
                    "who may see it does, {typed}: {html}"
                );
                let found: Value =
                    serde_json::from_str(&page(app, &s.reader.1, &asked).await).unwrap();
                assert_eq!(found["total"], json!(1), "{typed}: {found}");
                for cookies in [&s.outsider.1, ""] {
                    let all = page(app, cookies, &run).await;
                    assert!(!all.contains(&s.word), "{typed}: {all}");
                    let listed: Value = serde_json::from_str(&all).unwrap();
                    assert_eq!(listed["total"], json!(2), "both are listed, {typed}");
                    let guess = page(app, cookies, &asked).await;
                    assert!(!guess.contains(&s.word), "{typed}: {guess}");
                    let miss = page(app, cookies, &format!("{run}?fields.mood=qqqq")).await;
                    let total = |answer: &str| {
                        serde_json::from_str::<Value>(answer).unwrap()["total"].clone()
                    };
                    assert_eq!(
                        total(&guess),
                        total(&miss),
                        "a guess tells nothing, {typed}"
                    );
                    let html = page(app, cookies, &format!("/gather/{id}")).await;
                    assert!(!html.contains(&s.word), "{typed}: {html}");
                }
            }

            // The values the filter offers.
            let mut offered = listed.clone();
            offered["filters"][1] = json!({
                "field": "fields.mood", "operator": "equals", "value": null, "exposed": true,
                "widget": { "type": "dynamic_options", "source_field": "fields.mood" }
            });
            let id = gather(app, offered).await;
            for cookies in [&s.outsider.1, ""] {
                let html = page(app, cookies, &format!("/gather/{id}")).await;
                assert!(!html.contains(&s.word), "{typed}: {html}");
            }
        }

        // The comments joined to the item they are on.
        let relation = json!([{ "name": "said", "target_table": "item", "join_type": "inner",
                                "local_field": "id", "foreign_field": "host_id" }]);
        let mut joined = json!({
            "base_table": "item", "item_type": s.host_name,
            "relationships": relation,
            "fields": [{ "field_name": "id" },
                       { "field_name": "fields.mood", "table_alias": "said", "label": "mood" }],
        });
        let shown = gather(app, joined.clone()).await;
        joined["fields"] = json!([{ "field_name": "id" },
            { "field_name": "fields", "table_alias": "said", "label": "everything" }]);
        let all = gather(app, joined.clone()).await;
        joined["fields"] = json!([{ "field_name": "id" }]);
        joined["filters"] = json!([{ "field": "fields.mood", "table_alias": "said",
                                     "operator": "contains", "value": null, "exposed": true }]);
        let chosen = gather(app, joined).await;
        for cookies in [&s.outsider.1, ""] {
            for id in [&shown, &all] {
                let html = page(app, cookies, &format!("/api/v1/query/{id}/execute")).await;
                assert!(!html.contains(&s.word), "{html}");
            }
            let total = async |value: &str| {
                let run = format!("/api/v1/query/{chosen}/execute?fields.mood={value}");
                let answer = page(app, cookies, &run).await;
                serde_json::from_str::<Value>(&answer).unwrap()["total"].clone()
            };
            assert_eq!(
                total(&s.word).await,
                total("qqqq").await,
                "a guess tells nothing"
            );
        }
    });
}

/// A filter of a gather of comments offers each viewer the values of the comments they
/// may see and no other: none of a comment that waits or is under one that is gone, of
/// one on an item they may not open, or of a field they are not shown.
#[test]
fn a_filter_offers_the_values_of_the_comments_its_viewer_may_see() {
    run_test(async {
        let app = shared_app().await;
        // A limited field with a word in it, beside one that everybody is shown.
        let s = secret(app).await;
        app.state
            .content_types()
            .add_field_in_category(&s.comments, "place", "Place", "text", None)
            .await
            .expect("a field");
        let hidden_host = host_of(app, &s.host_name, "bg11p10 hidden").await;
        let mut moderate = COMMENTER.to_vec();
        moderate.push("administer comments");
        let moderator = account(app, "bg11p10-mod", &moderate).await.1;
        let chief = administrator(app).await;
        let mut made = Vec::new();
        for (host, place) in [
            (s.host, "Ameland"),
            (s.host, "Borkum"),
            (s.host, "Corvo"),
            (hidden_host, "Delos"),
        ] {
            let uri = format!("/api/v1/item/{host}/comments");
            let payload = json!({ "body": "x", "fields": { "place": place } });
            let answer = send_json(app, &s.outsider.1, "POST", &uri, &payload).await;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            made.push(
                answer.json()["id"]
                    .as_str()
                    .unwrap()
                    .parse::<Uuid>()
                    .unwrap(),
            );
        }
        for (sql, id) in [
            ("UPDATE item SET status = 0 WHERE id = $1", made[1]),
            (
                "UPDATE item SET thread = '0999.' || thread WHERE id = $1",
                made[2],
            ),
            ("UPDATE item SET status = 0 WHERE id = $1", hidden_host),
        ] {
            sqlx::query(sql).bind(id).execute(&app.db).await.unwrap();
            app.state.items().invalidate(id);
        }

        let of = |field: &str| {
            json!({ "field": format!("fields.{field}"), "operator": "equals", "value": null,
                    "exposed": true, "widget": { "type": "dynamic_options",
                                                 "source_field": format!("fields.{field}") } })
        };
        let id = gather(
            app,
            json!({ "base_table": "item", "kinds": ["comment"], "item_type": s.comments,
                    "fields": [{ "field_name": "id" }], "filters": [of("place"), of("mood")] }),
        )
        .await;
        let places = ["Ameland", "Borkum", "Corvo", "Delos"];
        for (who, cookies, sees, mood) in [
            ("a visitor", "", &places[..1], false),
            ("a reader", &s.reader.1, &places[..1], true),
            ("who wrote them", &s.outsider.1, &places[..2], false),
            ("a moderator", &moderator, &places[..2], false),
            ("an administrator", &chief, &places[..], true),
            ("a visitor again", "", &places[..1], false),
        ] {
            let html = page(app, cookies, &format!("/gather/{id}")).await;
            let offered = |value: &str| html.contains(&format!("<option value=\"{value}\""));
            let found: Vec<&str> = places.into_iter().filter(|p| offered(p)).collect();
            assert_eq!(found, sees, "{who}: {html}");
            assert_eq!(offered(&s.word), mood, "{who}: {html}");
        }

        // A comment taken down is not offered from a list made before.
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(made[0])
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(made[0]);
        let html = page(app, "", &format!("/gather/{id}")).await;
        assert!(!html.contains("<option value=\"Ameland\""), "{html}");
    });
}

/// A copy of a feed is good no more when who is shown a field of it changes: a field of
/// a comment or of an item is limited to roles, a role loses it, or it is deleted.
#[test]
fn a_kept_feed_is_not_good_once_a_field_is_hidden() {
    use axum::http::{Request, header};
    use tower::ServiceExt;
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let types = app.state.content_types();
        for (name, id) in [(&s.host_name, s.host), (&s.comments, s.comment)] {
            types
                .add_field(name, "place", "Place", "text")
                .await
                .expect("a field");
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(id)
                .bind(json!({ "place": "Ameland" }))
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(id);
        }
        let sessions = trovato_kernel::session::create_session_layer(
            &trovato_test_utils::env::redis_url(),
            tower_sessions::cookie::SameSite::Strict,
            trovato_kernel::session::CookieSecure::Always,
        )
        .await
        .unwrap();
        let limited = trovato_kernel::content::field_limits::FieldLimits {
            view: true,
            edit: false,
        };
        for (kind, of, cookies) in [
            ("comment", &s.comments, s.reader.1.as_str()),
            ("content", &s.host_name, ""),
        ] {
            let name = format!("bg11p10f_{}", suffix());
            let path = format!("/rss/{name}.xml");
            let mut definition = json!({ "base_table": "item", "item_type": of });
            if kind == "comment" {
                definition["kinds"] = json!([kind]);
            }
            let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
                "query_id": name, "label": "Kept", "plugin": "core", "definition": definition,
                "display": { "items_per_page": 50, "feed": { "path": path, "title": "Kept" } },
            }))
            .unwrap();
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .unwrap();
            let owned = name.clone();
            defer_cleanup(move || async move {
                let _ = app.state.gather().delete_query(&owned).await;
            });
            let ask = async |tag: &str| {
                let request = Request::get(&path)
                    .header(header::COOKIE, cookies)
                    .header(header::IF_NONE_MATCH, tag)
                    .body(axum::body::Body::empty())
                    .unwrap();
                let feed =
                    trovato_kernel::routes::feed::build_feed_router(std::slice::from_ref(&query))
                        .with_state(app.state.clone())
                        .layer(sessions.clone());
                let answer = feed.oneshot(request).await.unwrap();
                let tag = answer.headers()[header::ETAG].to_str().unwrap().to_string();
                (answer.status(), tag)
            };
            let (status, tag) = ask("\"none\"").await;
            assert_eq!(status, StatusCode::OK, "{kind}");
            assert_eq!(ask(&tag).await.0, StatusCode::NOT_MODIFIED, "{kind}");
            if kind == "comment" {
                sqlx::query(
                    "DELETE FROM role_permissions WHERE permission = $2 AND role_id IN \
                     (SELECT role_id FROM user_roles WHERE user_id = $1)",
                )
                .bind(s.reader.0)
                .bind(trovato_kernel::content::field_limits::permission(
                    "view", of, "mood",
                ))
                .execute(&app.db)
                .await
                .unwrap();
                app.state.permissions().invalidate_user(s.reader.0);
            } else {
                types
                    .set_field_limits(of, &[("place".to_string(), limited)])
                    .await
                    .expect("limit the field");
            }
            let (status, tag) = ask(&tag).await;
            assert_eq!(status, StatusCode::OK, "{kind}");
            if kind == "comment" {
                types
                    .delete_field(of, "place")
                    .await
                    .expect("delete the field");
                assert_eq!(ask(&tag).await.0, StatusCode::OK, "a field deleted");
            }
        }
    });
}

/// Whatever the comments hold in a field the viewer may not see, a gather gives
/// them the same rows in the same order, with the same total and the same
/// values to choose from: the two comments change values, and nothing they read
/// changes, while who may see the field reads something else. The field is named
/// as a filter, an order and a join name it, with `fields.` before it and, for
/// the operators that take it so, without.
#[test]
fn a_gather_answers_the_same_whatever_a_limited_field_holds() {
    run_test(async {
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let s = secret_in(app, &mood).await;
        let (one, two) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());
        // As a list of one, which a tag operator reads too.
        let hold = async |first: &str, second: &str| {
            for (id, value) in [(s.comment, first), (s.other, second)] {
                sqlx::query(
                    "UPDATE item SET fields = jsonb_set(fields, ARRAY[$3], jsonb_build_array($2::text)) \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(value)
                .bind(&mood)
                .execute(&app.db)
                .await
                .unwrap();
                app.state.items().invalidate(id);
            }
        };
        hold(&one, &two).await;

        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let newest = json!([{ "field": "created", "direction": "desc" }]);
        let mut cases: Vec<(String, Value, String)> = Vec::new();
        let filter = |field: &str, operator: Value, value: Value, exposed: bool| json!({ "field": field, "operator": operator, "value": value, "exposed": exposed });
        for typed in [true, false] {
            let mut listed = json!({
                "base_table": "item", "kinds": ["comment"], "filters": [on_host],
                "sorts": newest,
                "fields": [{ "field_name": "id" }]
            });
            if typed {
                listed["item_type"] = json!(s.comments);
            }
            let mut case = |what: &str, change: Value, asked: &str| {
                let mut definition = listed.clone();
                for (key, value) in change.as_object().unwrap() {
                    definition[key] = value.clone();
                }
                cases.push((
                    format!("{what}, typed {typed}"),
                    definition,
                    asked.to_string(),
                ));
            };
            for (field, operator) in [
                (format!("fields.{mood}"), json!("contains")),
                (format!("fields.{mood}"), json!("has_tag")),
                (mood.clone(), json!("has_tag")),
                (mood.clone(), json!("has_any_tag")),
                (mood.clone(), json!("has_tag_or_descendants")),
                (mood.clone(), json!({ "custom": "jsonb_array_contains" })),
                (
                    format!("fields.{mood}"),
                    json!({ "custom": "jsonb_array_contains" }),
                ),
            ] {
                let what = format!("{field} {operator}");
                let own = filter(&field, operator.clone(), json!(one), false);
                case(
                    &format!("own {what}"),
                    json!({ "filters": [on_host, own] }),
                    "",
                );
                let grouped =
                    json!({ "filter_groups": [{ "conjunction": "or", "filters": [own] }] });
                case(&format!("grouped {what}"), grouped, "");
                let asked = filter(&field, operator, Value::Null, true);
                case(
                    &format!("asked {what}"),
                    json!({ "filters": [on_host, asked] }),
                    &format!("?{field}={one}"),
                );
            }
            // (A listing of every type has no order by all the fields where any
            // type hides one, another test's included.)
            for field in [format!("fields.{mood}"), "fields".to_string()] {
                if field == "fields" && !typed {
                    continue;
                }
                let sorts = json!([{ "field": field, "direction": "asc" }]);
                case(
                    &format!("ordered by {field}"),
                    json!({ "sorts": sorts }),
                    "",
                );
            }
        }
        let path = format!("fields.{mood}");
        let related = |relation: Value, more: Value| {
            let mut definition = json!({
                "base_table": "item", "item_type": s.host_name, "sorts": newest,
                "filters": [{ "field": "id", "operator": "equals", "value": s.host }],
                "relationships": [{ "name": "_n", "target_table": "item", "join_type": "inner",
                                    "local_field": "id", "foreign_field": "host_id" }],
                "fields": [{ "field_name": "id" }, { "field_name": "comment_count" },
                           { "field_name": "id", "table_alias": "_n", "label": "said" }]
            });
            for (key, value) in relation.as_object().unwrap() {
                definition["relationships"][0][key] = value.clone();
            }
            for (key, value) in more.as_object().unwrap() {
                definition[key] = value.clone();
            }
            definition
        };
        let chosen = json!({ "field": path, "operator": "contains", "value": one });
        let mut of_said = chosen.clone();
        of_said["table_alias"] = json!("_n");
        cases.push((
            "joined, chosen".to_string(),
            related(json!({}), json!({ "filters": [of_said] })),
            String::new(),
        ));
        cases.push((
            "joined, ordered".to_string(),
            related(
                json!({}),
                json!({ "sorts": [{ "field": path, "table_alias": "_n",
                                    "direction": "asc" }] }),
            ),
            String::new(),
        ));
        for join_type in ["inner", "left", "right"] {
            cases.push((
                format!("{join_type} joined on a condition"),
                related(
                    json!({ "join_type": join_type, "conditions": [chosen] }),
                    json!({}),
                ),
                String::new(),
            ));
        }

        // Items by whether the comment holds the word, which it does before and
        // the other one after.
        let that = json!({ "field": "id", "operator": "equals", "value": s.comment });
        for operator in ["exists", "not_exists"] {
            cases.push((
                operator.to_string(),
                related(
                    json!({ "mode": "exists", "conditions": [that, chosen] }),
                    json!({
                        "fields": [{ "field_name": "id" }],
                        "filters": [
                            { "field": "id", "operator": "equals", "value": s.host },
                            { "field": "_n", "operator": operator, "value": null }
                        ]
                    }),
                ),
                String::new(),
            ));
        }

        let mut told = Vec::new();
        for (what, definition, asked) in &cases {
            let id = gather(app, definition.clone()).await;
            told.push((what, format!("/api/v1/query/{id}/execute{asked}")));
        }
        let read = async |cookies: &str| {
            let mut answers = Vec::new();
            for (_, uri) in &told {
                let answer = get(app, cookies, uri).await;
                assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.html);
                let answer: Value = serde_json::from_str(&answer.html).unwrap();
                assert!(answer["data"].is_array(), "{answer}");
                answers.push(json!([answer["data"], answer["total"]]));
            }
            answers
        };
        let all = async || {
            let (reader, outsider) = (&s.reader.1, &s.outsider.1);
            let (reader, outsider, visitor) = tokio::join!(read(reader), read(outsider), read(""));
            [reader, outsider, visitor]
        };
        let before = all().await;
        hold(&two, &one).await;
        for (viewer, after) in all().await.into_iter().enumerate() {
            for (n, (what, _)) in told.iter().enumerate() {
                let same = before[viewer][n] == after[n];
                assert_eq!(
                    same,
                    viewer > 0,
                    "{what}, viewer {viewer}: {} then {}",
                    before[viewer][n],
                    after[n]
                );
            }
        }
    });
}

/// A plugin's gather over a table of its own, joined to the comments, gives no
/// comment of a type that hides from the viewer a field it reads: not in a
/// `RIGHT` join either, which keeps the rows its condition refuses.
#[test]
fn a_plugins_own_table_joins_no_hidden_field() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let table = format!("bg11p10_{}", suffix());
        let (db, owned) = (app.db.clone(), table.clone());
        defer_cleanup(move || async move {
            let drop = format!("DROP TABLE IF EXISTS {owned}");
            let _ = sqlx::query(sqlx::AssertSqlSafe(drop)).execute(&db).await;
        });
        for sql in [
            format!("CREATE TABLE {table} (id uuid, about uuid)"),
            format!(
                "INSERT INTO {table} VALUES (gen_random_uuid(), '{}')",
                s.comment
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .unwrap();
        }
        let ask = async |viewer: Option<UserContext>, join: &str, field: &str| {
            let definition = serde_json::from_value(json!({
                "base_table": table, "stage_aware": false,
                "relationships": [{ "name": "said", "target_table": "item", "join_type": join,
                                    "local_field": "about", "foreign_field": "id" }],
                "filters": [{ "field": "host_id", "table_alias": "said", "operator": "equals",
                              "value": s.host }],
                "fields": [{ "field_name": field, "table_alias": "said", "label": "told" }]
            }))
            .unwrap();
            let context = trovato_kernel::gather::QueryContext {
                viewer,
                ..Default::default()
            };
            let scope = trovato_kernel::gather::PluginScope {
                own_base: true,
                own_tables: vec![table.clone()],
            };
            let live = [trovato_kernel::models::stage::LIVE_STAGE_ID];
            let answer = app
                .state
                .gather()
                .execute_for_plugin(&definition, 1, 50, &live, &context, &scope)
                .await
                .expect("the plugin's gather");
            (answer.total, json!(answer.items).to_string())
        };
        let outsider = || {
            let held = COMMENTER.iter().map(|p| (*p).to_string()).collect();
            Some(UserContext::authenticated(s.outsider.0, held))
        };
        // A right join gives every comment on the item, an inner one the row's.
        for (join, comments) in [("inner", 1), ("right", 2)] {
            let (total, told) = ask(Some(admin()), join, "fields.mood").await;
            assert_eq!(total, comments, "{join}: {told}");
            assert!(told.contains(&s.word), "{join}: {told}");
            for viewer in [outsider(), Some(UserContext::anonymous()), None] {
                let (total, told) = ask(viewer.clone(), join, "fields.mood").await;
                assert_eq!(
                    (total, told.contains(&s.word)),
                    (0, false),
                    "{join}: {told}"
                );
                // What reads no hidden field finds them.
                assert_eq!(ask(viewer, join, "fields.body").await.0, comments, "{join}");
            }
        }
    });
}

/// No tool, item route or translation gives the fields of a comment, limited or
/// not, past the comment's own pages.
#[test]
fn no_other_door_opens_onto_a_comments_field() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        let s = secret(app).await;
        let raw = common::tool_token(app, s.outsider.0).await;
        for (tool, input) in [
            ("item_get", json!({ "id": s.comment })),
            ("item_list", json!({ "type": s.comments })),
            ("search_query", json!({ "query": s.word })),
            ("gather_list", json!({})),
        ] {
            let (_, body) = common::call_tool(app, &raw, tool, input).await;
            assert!(!body.to_string().contains(&s.word), "{tool}: {body}");
        }
        let id = s.comment;
        for uri in [
            format!("/item/{id}"),
            format!("/api/v1/item/{id}"),
            format!("/item/{id}/revisions"),
            format!("/item/{id}/translate"),
            format!("/item/{id}/translate/fr"),
            format!("/fr/item/{id}"),
            format!("/api/v1/item/{id}/translations"),
            format!("/api/v1/item/{id}/translations/fr"),
        ] {
            let mut answer = get(app, &s.outsider.1, &uri).await;
            if answer.status.is_redirection() {
                let to = answer.location.clone();
                answer = get(app, &s.outsider.1, &to).await;
            }
            assert!(!answer.html.contains(&s.word), "{uri}: {}", answer.html);
        }
        // Nor does any screen of an item, to one who may edit every comment.
        let change = json!({ "fields": { "body": { "value": "again", "format": "plain_text" } } });
        let change = serde_json::from_value(change).unwrap();
        let items = app.state.items();
        items.update(id, change, &admin()).await.expect("a version");
        let all = versions(app, id).await;
        let pages = item_pages(id, [all[0], all[all.len() - 1]]);
        let held = [COMMENTER, EVERY_COMMENT].concat();
        let (_, editor) = account(app, "bg11p10-every", &held).await;
        for uri in &pages {
            let answer = get(app, &editor, uri).await;
            assert!(!answer.html.contains(&s.word), "{uri}: {}", answer.html);
        }
        let compared = page(app, &s.reader.1, &pages[7]).await;
        assert!(compared.contains("again"), "{compared}");
        // The search page repeats the words asked for, as often as it does those
        // of a search that nothing answers.
        let nothing = format!("nnn{}", suffix());
        for cookies in [&s.outsider.1, "", &s.reader.1] {
            let mut said = Vec::new();
            for word in [&s.word, &nothing] {
                let html = page(app, cookies, &format!("/search?q={word}")).await;
                said.push(html.matches(word.as_str()).count());
            }
            assert_eq!(said[0], said[1], "/search shows the value");
        }
        // Nobody translates a comment, so no translation holds the value.
        let refused = app
            .state
            .items()
            .save_translation(
                s.comment,
                "fr",
                "Titre",
                &json!({ "mood": "traduit" }),
                &admin(),
            )
            .await;
        assert!(refused.is_err(), "a comment is not translated");
    });
}

/// A comment's own text, and what the kernel keeps beside it, are shown and
/// written by rules of their own that no limit reaches, so none can be set on
/// them: the Field access screen and the tool offer the added fields alone, and
/// a config file that carries such a limit is refused.
#[test]
fn a_comments_own_fields_take_no_limit() {
    run_test(async {
        use trovato_kernel::config_storage::DirectConfigStorage;
        use trovato_kernel::config_storage::yaml::{export_config, import_config};
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let comments = comment_type(app, &[text(&mood, "Mood")]).await;
        let (boss, cookies) = common::owned_login(app, "bg11p10-lim", true).await;
        let screen = format!("/admin/structure/types/{comments}/access");
        let html = page(app, &cookies, &screen).await;
        assert!(html.contains(&format!("any__{mood}__view")), "{html}");
        for own in ["body", "parent", "tombstone"] {
            assert!(!html.contains(&format!("any__{own}__")), "{own}: {html}");
        }
        // Posted all the same, it changes nothing.
        let any = format!("any__{mood}__view");
        let any_edit = format!("any__{mood}__edit");
        let pairs = [(any.as_str(), "1"), (any_edit.as_str(), "1")];
        let answer = submit(app, &cookies, &screen, "field_access_form", &screen, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let limits = async || -> Vec<(String, bool)> {
            let settings: Value = sqlx::query_scalar("SELECT settings FROM item_type_of($1, $2)")
                .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                .bind(&comments)
                .fetch_one(&app.db)
                .await
                .unwrap();
            let fields = settings["fields"].as_array().unwrap().clone();
            let limited = |f: &Value| f["settings"].get("access").is_some();
            let name = |f: &Value| f["field_name"].as_str().unwrap().to_string();
            fields.iter().map(|f| (name(f), limited(f))).collect()
        };
        assert!(limits().await.iter().all(|(_, limited)| !limited));

        let boss: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&boss)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let raw = common::tool_token(app, boss).await;
        let mut told = Vec::new();
        for field in ["body", "parent", "tombstone", mood.as_str()] {
            let rule = |operation: &str| json!({ "field": field, "operation": operation, "anyone": false });
            let input = json!({ "content_type": comments, "rules": [rule("view"), rule("edit")] });
            let (status, body) = common::call_tool(app, &raw, "field_access_set", input).await;
            told.push((
                field,
                status == StatusCode::OK,
                body.to_string().contains(field),
            ));
        }
        let refused = |field| (field, false, true);
        assert_eq!(
            told,
            [
                refused("body"),
                refused("parent"),
                refused("tombstone"),
                (&mood, true, true)
            ]
        );
        let own = |name: &str| (name.to_string(), false);
        assert_eq!(
            limits().await,
            [
                own("body"),
                own("parent"),
                own("tombstone"),
                (mood.clone(), true)
            ]
        );

        // The type's own file goes in again, and one with a limit on the text does not.
        let (out, one) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let storage = DirectConfigStorage::new(app.db.clone());
        export_config(&storage, &app.db, out.path(), false)
            .await
            .expect("export");
        let file = format!("item_type.{comments}.yml");
        let good = std::fs::read_to_string(out.path().join(&file)).unwrap();
        std::fs::write(one.path().join(&file), &good).unwrap();
        import_config(&storage, &app.db, one.path(), false)
            .await
            .expect("the type as it is");
        let mut wrong: serde_yml::Value = serde_yml::from_str(&good).unwrap();
        wrong["settings"]["fields"][0]["settings"] =
            serde_yml::from_str("{ access: { view: true } }").unwrap();
        std::fs::write(
            one.path().join(&file),
            serde_yml::to_string(&wrong).unwrap(),
        )
        .unwrap();
        let refused = import_config(&storage, &app.db, one.path(), false)
            .await
            .expect_err("a limit on the text");
        let said = format!("{refused:#}");
        assert!(said.contains("body") && said.contains("access"), "{said}");
        assert!(!limits().await[0].1);
        // What limits nothing is no limit.
        for open in ["{ access: {} }", "{ access: { view: false } }"] {
            wrong["settings"]["fields"][0]["settings"] = serde_yml::from_str(open).unwrap();
            std::fs::write(
                one.path().join(&file),
                serde_yml::to_string(&wrong).unwrap(),
            )
            .unwrap();
            import_config(&storage, &app.db, one.path(), false)
                .await
                .unwrap_or_else(|e| panic!("{open}: {e:#}"));
        }
    });
}

/// What a writer may not edit is refused by its name alone: the answer is the
/// same whether the comment holds a value there or none, and whether what is
/// sent is that value, another or nothing.
#[test]
fn a_refused_write_tells_nothing_of_what_is_held() {
    run_test(async {
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let s = secret_in(app, &mood).await;
        for body in ["Holds one", "Holds none"] {
            let answer = say(app, &s.outsider.1, s.host, &[("body", body)]).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        }
        let mine = stored(app, s.host).await;
        let (holds, empty) = (mine[2].0, mine[3].0);
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(holds)
            .bind(json!({ &mood: s.word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(holds);
        let mine = stored(app, s.host).await;

        let formatted = json!({ "value": "x", "format": "full_html" });
        let sent = [
            json!(s.word),
            json!("another"),
            Value::Null,
            json!([]),
            formatted,
        ];
        let raw = common::tool_token(app, s.outsider.0).await;
        let mut answers: std::collections::BTreeMap<&str, std::collections::BTreeSet<String>> =
            Default::default();
        // Every answer names its own request.
        let same = |told: &str, id: Uuid| {
            let request = regex::Regex::new(r#""request_id":\s*"[^"]*""#).unwrap();
            let told = told.replace(&id.to_string(), "");
            request.replace_all(&told, "").into_owned()
        };
        for value in &sent {
            let fields = json!({ &mood: value });
            for id in [holds, empty] {
                let uri = format!("/api/v1/comment/{id}");
                let change = json!({ "body": "Changed", "fields": fields });
                let answer = send_json(app, &s.outsider.1, "PUT", &uri, &change).await;
                assert_eq!(
                    answer.status,
                    StatusCode::FORBIDDEN,
                    "{value}: {}",
                    answer.html
                );
                let told = same(&answer.html, id);
                answers.entry("change").or_default().insert(told);

                let input = json!({ "id": id, "fields": fields });
                let (status, body) = common::call_tool(app, &raw, "item_update", input).await;
                let told = same(&format!("{status} {body}"), id);
                answers.entry("tool").or_default().insert(told);
            }
            let uri = format!("/api/v1/item/{}/comments", s.host);
            let new = json!({ "body": "New", "fields": fields });
            let answer = send_json(app, &s.outsider.1, "POST", &uri, &new).await;
            assert_eq!(
                answer.status,
                StatusCode::FORBIDDEN,
                "{value}: {}",
                answer.html
            );
            let told = same(&answer.html, s.host);
            answers.entry("new").or_default().insert(told);
        }
        // The item route's JSON, where what is held is in a format its writer may
        // not use: a right guess is answered as a wrong one is.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(holds)
            .bind(json!({ &mood: sent[4] }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(holds);
        for value in &sent {
            for id in [holds, empty] {
                let change = json!({ "fields": { &mood: value } });
                let uri = format!("/item/{id}/edit");
                let answer = send_json(app, &s.outsider.1, "POST", &uri, &change).await;
                let told = same(&format!("{} {}", answer.status, answer.html), id);
                answers.entry("item route").or_default().insert(told);
            }
        }
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(holds)
            .bind(json!({ &mood: s.word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(holds);
        for (door, told) in &answers {
            assert_eq!(told.len(), 1, "{door} answers one thing: {told:?}");
        }
        let after = stored(app, s.host).await;
        assert_eq!(after, mine, "nothing was written");

        // The forms ask for none of it and read none of it.
        let mut told = std::collections::BTreeSet::new();
        for value in [s.word.as_str(), "another", ""] {
            for id in [holds, empty] {
                let edit = format!("/comment/{id}/edit");
                let pairs = [("body", "Changed"), (mood.as_str(), value)];
                let answer = submit(app, &s.outsider.1, &edit, "comment_edit", &edit, &pairs).await;
                let html = answer.html.replace(&id.to_string(), "");
                told.insert(format!("{} {html}", answer.status));
            }
        }
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(stored(app, s.host).await[2].2[&mood], json!(s.word));
    });
}

/// What an erased account's comment leaves behind has none of its values in any
/// version, and holds back none that nobody else may have: another comment can
/// then be given it.
#[test]
fn an_erased_comment_leaves_no_value_and_no_claim() {
    run_test(async {
        let app = shared_app().await;
        let mut ticket = text("ticket", "Ticket");
        ticket["settings"] = json!({ "constraints": { "unique": true } });
        let comments = comment_type(app, &[ticket]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 erased").await;
        let (writer, cookies) = account(app, "bg11p10-gone", COMMENTER).await;
        let (_, other) = account(app, "bg11p10-stay", COMMENTER).await;
        let (first, second) = (format!("t{}", suffix()), format!("u{}", suffix()));
        let answer = say(app, &cookies, host, &[("body", "One"), ("ticket", &first)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let id = stored(app, host).await[0].0;
        let edit = format!("/comment/{id}/edit");
        let pairs = [("body", "Two"), ("ticket", second.as_str())];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let answer = answer_to(app, &other, host, id, &[("body", "A reply")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);

        let claims = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM item_unique WHERE item_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let versions = async || -> Vec<String> {
            sqlx::query_scalar("SELECT fields::text FROM item_revision WHERE item_id = $1")
                .bind(id)
                .fetch_all(&app.db)
                .await
                .unwrap()
        };
        let holds = |all: &[String]| {
            all.iter()
                .filter(|v| v.contains(&first) || v.contains(&second))
                .count()
        };
        assert_eq!((claims().await, holds(&versions().await)), (1, 2));
        let taken = say(app, &other, host, &[("body", "Mine"), ("ticket", &second)]).await;
        // Refused as the save finds it, on the form still holding what was typed.
        assert!(!taken.status.is_redirection(), "another holds it");
        let form = common::form_in(&taken.html, "comment_form").expect("the form again");
        assert!(
            refused_beside(form, "ticket") && form.contains(&second) && form.contains("Mine"),
            "{form}"
        );
        assert_eq!(stored(app, host).await.len(), 2, "nothing was written");

        assert!(
            Box::pin(trovato_kernel::models::User::delete(&app.db, writer))
                .await
                .expect("erase the account")
        );
        assert_eq!((claims().await, holds(&versions().await)), (0, 0));
        let answer = say(app, &other, host, &[("body", "Mine"), ("ticket", &second)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
    });
}

/// Deleting a limited field asks with a word on what goes with it: the limit
/// does, the values stay. An open field has nothing to say.
#[test]
fn deleting_a_limited_field_says_its_limit_goes() {
    run_test(async {
        let app = shared_app().await;
        let mut shut = text("shut", "Shut");
        shut["settings"] = json!({ "access": { "view": true } });
        let comments = comment_type(app, &[shut, text("open", "Open")]).await;
        let boss = administrator(app).await;
        for (field, said) in [("shut", true), ("open", false)] {
            let ask = format!("/admin/structure/types/{comments}/fields/{field}/delete");
            let html = page(app, &boss, &ask).await;
            assert_eq!(html.contains("limit goes with it"), said, "{field}: {html}");
            assert_eq!(
                html.contains("nobody is shown them"),
                said,
                "{field}: {html}"
            );
            assert!(!html.contains("everybody who may see the item"), "{html}");
        }
        // Content goes on showing what is stored in it, and the page says so.
        let page_type = host_type(app, None).await;
        let mut shut = text("shut", "Shut");
        shut["settings"] = json!({ "access": { "view": true } });
        app.state
            .content_types()
            .replace(&page_type, &page_type, None, json!({ "fields": [shut] }))
            .await
            .expect("a limited field of content");
        let ask = format!("/admin/structure/types/{page_type}/fields/shut/delete");
        let html = page(app, &boss, &ask).await;
        assert!(html.contains("limit goes with it"), "{html}");
        assert!(html.contains("everybody who may see the item"), "{html}");
        assert!(!html.contains("nobody is shown them"), "{html}");
    });
}

/// Deleting a limited field takes its limit away and keeps its values, so nobody
/// is told what the comments hold there, by any route that answers with a whole
/// comment, a column of one, or a choice or an order made by one: a field the
/// type does not have is a field no comment has. The administrator too, whose
/// save of the whole comment keeps the value all the same. A new field of the
/// name shows it.
#[test]
fn a_deleted_fields_values_are_told_to_nobody() {
    run_test(async {
        let app = shared_app().await;
        let mood = format!("mood_{}", suffix());
        let s = secret_in(app, &mood).await;
        app.state
            .content_types()
            .delete_field(&s.comments, &mood)
            .await
            .expect("delete the field");
        app.state
            .content_types()
            .add_field(&s.comments, "place", "Place", "text")
            .await
            .expect("another field");
        let path = format!("fields.{mood}");
        let on_host = json!({ "field": "host_id", "operator": "equals", "value": s.host });
        let base = |more: Value| {
            let mut made = json!({ "base_table": "item", "kinds": ["comment"],
                                   "filters": [on_host] });
            for (key, value) in more.as_object().unwrap() {
                made[key] = value.clone();
            }
            made
        };
        let filter = |operator: &str, value: Value| json!({ "filters": [on_host, { "field": path, "operator": operator, "value": value }] });
        let joined = |fields: Value| {
            json!({ "base_table": "item", "item_type": s.host_name, "fields": fields,
                    "relationships": [{ "name": "said", "target_table": "item",
                        "join_type": "inner", "local_field": "id", "foreign_field": "host_id" }] })
        };
        let column = json!([{ "field_name": "id" },
            { "field_name": path, "table_alias": "said", "label": "mood" }]);
        let whole = json!([{ "field_name": "id" },
            { "field_name": "fields", "table_alias": "said", "label": "everything" }]);
        let typed = json!({ "item_type": s.comments });
        // Each gather, and how many comments of the two it lists.
        let gathers = [
            ("whole rows", base(json!({})), 2),
            ("whole rows of the type", base(typed), 2),
            (
                "the column",
                base(json!({ "fields": [{ "field_name": "id" },
                                        { "field_name": path, "label": "mood" }] })),
                2,
            ),
            (
                "the fields",
                base(json!({ "fields": [{ "field_name": "id" }, { "field_name": "fields" }] })),
                2,
            ),
            (
                "chosen by the value",
                base(filter("equals", json!(s.word))),
                0,
            ),
            (
                "chosen by another",
                base(filter("not_equals", json!(s.word))),
                0,
            ),
            ("chosen by any", base(filter("is_not_null", Value::Null)), 0),
            ("chosen by none", base(filter("is_null", Value::Null)), 2),
            ("a joined column", joined(column), 2),
            ("a joined comment", joined(whole), 2),
        ];
        let boss = administrator(app).await;
        let everyone = [boss.as_str(), &s.reader.1, &s.outsider.1, ""];
        let mut told = Vec::new();
        for (what, definition, rows) in gathers {
            let id = gather(app, definition).await;
            for (who, cookies) in ["boss", "reader", "outsider", "visitor"]
                .iter()
                .zip(everyone)
            {
                let html = page(app, cookies, &format!("/api/v1/query/{id}/execute")).await;
                let listed: Value = serde_json::from_str(&html).unwrap();
                if html.contains(&s.word) || listed["total"] != json!(rows) {
                    told.push(format!("{what}, {who}: {}", listed["total"]));
                }
            }
        }
        // The order: the two comments change values, and the rows stay put.
        let id = gather(
            app,
            base(json!({ "sorts": [{ "field": path, "direction": "asc" }],
                         "fields": [{ "field_name": "id" }] })),
        )
        .await;
        let order = async || {
            let html = page(app, &boss, &format!("/api/v1/query/{id}/execute")).await;
            serde_json::from_str::<Value>(&html).unwrap()["data"].clone()
        };
        let before = order().await;
        assert_eq!(before.as_array().map(Vec::len), Some(2), "{before}");
        let hold = async |id: Uuid, value: &str| {
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(id)
                .bind(json!({ mood.as_str(): value }))
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(id);
        };
        hold(s.comment, "zzzz").await;
        hold(s.other, "aaaa").await;
        if order().await != before {
            told.push("the order".to_string());
        }
        hold(s.comment, &s.word).await;

        // One comment, by every door.
        for (who, cookies) in ["boss", "reader", "outsider", "visitor"]
            .iter()
            .zip(everyone)
        {
            for uri in [
                format!("/api/v1/item/{}", s.comment),
                format!("/api/v1/comment/{}", s.comment),
                format!("/api/v1/item/{}/comments", s.host),
                format!("/item/{}", s.host),
            ] {
                let mut answer = get(app, cookies, &uri).await;
                if answer.status.is_redirection() {
                    let to = answer.location.clone();
                    answer = get(app, cookies, &to).await;
                }
                assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.html);
                if answer.html.contains(&s.word) {
                    told.push(format!("{uri}, {who}"));
                }
            }
        }
        let mut comment = app
            .state
            .items()
            .load(s.comment)
            .await
            .unwrap()
            .expect("the comment");
        app.state
            .items()
            .filter_item_fields(&mut comment, &admin(), "view")
            .await;
        if comment.fields.get(&mood).is_some() {
            told.push("a comment read for a tool or a plugin".to_string());
        }
        assert!(told.is_empty(), "told: {told:#?}");

        // Whoever saves the whole comment as they read it keeps what is there.
        comment.fields["place"] = json!("Oslo");
        app.state
            .items()
            .update(
                s.comment,
                serde_json::from_value(json!({ "fields": comment.fields })).unwrap(),
                &admin(),
            )
            .await
            .expect("save the comment")
            .expect("the comment");
        let kept = stored(app, s.host).await.remove(0).2;
        assert_eq!(kept["place"], json!("Oslo"), "{kept}");
        assert_eq!(kept[&mood], json!(s.word), "{kept}");

        app.state
            .content_types()
            .add_field(&s.comments, &mood, "Mood", "text")
            .await
            .expect("the field again");
        let html = page(app, "", &format!("/api/v1/comment/{}", s.comment)).await;
        assert!(html.contains(&s.word), "a new field of the name: {html}");
    });
}

/// What everybody is shown of a comment is told to a plugin value by value: a
/// link to an item a visitor may not open is left out, its text included, and
/// neither a link nor a reference says which item or tag it names.
#[test]
fn a_plugin_is_told_the_values_everybody_is_shown() {
    run_test(async {
        let app = recording_app();
        let host_name = host_type(app, None).await;
        let field = |name: &str, kind: Value, many: bool| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": if many { -1 } else { 1 }, "settings": {} })
        };
        let comments = comment_type(
            app,
            &[
                text("mood", "Mood"),
                text("empty", "Empty"),
                field("links", json!("Link"), true),
                field("link", json!("Link"), false),
                field("near", json!({ "RecordReference": host_name }), false),
            ],
        )
        .await;
        let talked = host_type(app, Some(&comments)).await;
        let host = host_of(app, &talked, "bg11p10 public").await;
        let open = host_of(app, &host_name, "bg11p10 open").await;
        let shut = host_of(app, &host_name, "bg11p10 shut").await;
        let hidden = serde_json::from_value(json!({ "status": 0 })).unwrap();
        app.state
            .items()
            .update(shut, hidden, &admin())
            .await
            .expect("unpublish");
        let payload = json!({ "body": "said", "fields": {
            "mood": "glad",
            "links": [
                { "target_item": open, "title": "Open to all" },
                { "target_item": shut, "title": "Merger with Acme" },
                { "target_item": open },
                { "uri": "https://example.com/casino", "title": "Play" },
            ],
            "link": { "target_item": shut, "title": "Merger with Acme" },
            "near": open,
        } });
        let uri = format!("/api/v1/item/{host}/comments");
        let boss = administrator(app).await;
        let answer = send_json(app, &boss, "POST", &uri, &payload).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let id: Uuid = answer.json()["id"].as_str().unwrap().parse().unwrap();
        let key = format!("plugin.{PLUGIN}.c.{}", id.simple());
        let (pool, owned) = (app.db.clone(), key.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                .bind(owned)
                .execute(&pool)
                .await;
        });
        let calls = match trovato_kernel::models::SiteConfig::get(&app.db, &key)
            .await
            .unwrap()
        {
            Some(Value::String(raw)) => serde_json::from_str(&raw).unwrap(),
            Some(calls) => calls,
            None => panic!("nothing recorded"),
        };
        assert_eq!(
            calls[0]["payload"]["public_fields"],
            json!({
                "mood": "glad",
                "empty": null,
                // The third has no text of its own: a page prints the item's title.
                "links": [{ "title": "Open to all" }, { "title": "bg11p10 open" },
                          { "uri": "https://example.com/casino", "title": "Play" }],
                "link": null,
            }),
            "{calls}"
        );
    });
}

// =============================================================================
// A person's own data export
// =============================================================================

/// The writer of a comment is given, in the export of their own data, what the
/// pages show them of it: not a field limited to others that a moderator filled
/// in, nor a value whose field is gone. One whose role may see the field has it.
#[test]
fn a_persons_export_gives_what_they_may_see_of_their_comments() {
    run_test(async {
        let app = shared_app().await;
        let made = secret_in(app, "shut").await;
        app.state
            .content_types()
            .add_field(&made.comments, "open", "Open", "text")
            .await
            .expect("give the type an open field");
        for ((who, cookies), sees) in [(&made.outsider, false), (&made.reader, true)] {
            for held in [
                json!({ "shut": "between us", "open": "for all", "gone": "of old" }),
                json!({ "shut": "between us", "gone": "of old" }),
            ] {
                let id = common::comments::Seed::new(made.host, *who, "in my words")
                    .store(&app.db)
                    .await;
                sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                    .bind(id)
                    .bind(&made.comments)
                    .bind(&held)
                    .execute(&app.db)
                    .await
                    .unwrap();
                let _ = app
                    .state
                    .rate_limiter()
                    .reset("data_export", &who.to_string())
                    .await;
                let export = get(app, cookies, "/user/data-export.json").await;
                assert_eq!(export.status, StatusCode::OK, "{}", export.html);
                assert_eq!(export.html.contains("between us"), sees, "{}", export.html);
                assert!(!export.html.contains("of old"), "{}", export.html);
                let export = export.json();
                let mine = export["comments"].as_array().unwrap().iter();
                let mine = mine
                    .filter(|c| c["trovato:id"] == json!(id))
                    .collect::<Vec<_>>();
                assert_eq!(mine.len(), 1, "{export}");
                assert!(mine[0]["content"].as_str().unwrap().contains("in my words"));
                let mut may = held.as_object().unwrap().clone();
                may.remove("gone");
                if !sees {
                    may.remove("shut");
                }
                let given = mine[0].get("trovato:fields").cloned();
                // A comment with nothing to show says nothing of fields.
                assert_eq!(given, (!may.is_empty()).then_some(Value::Object(may)));
            }
        }
    });
}

/// A gather that lists comments beside profiles keeps the rule of each: whoever may not
/// see the comments' field, or may not open the profile, is told by no match, order or
/// total what either holds under the name the gather reads.
#[test]
fn a_gather_of_comments_beside_profiles_keeps_both_rules() {
    run_test(async {
        let app = shared_app().await;
        // A name that both have a field of: what is under any other is nobody's to see.
        let s = secret_in(app, "digest_frequency").await;
        let (person, _) = account(app, "bg11p10-prof", &[]).await;
        let word = format!("ppp{}", suffix());
        let profile = profile_of(app, person).await;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(profile)
            .bind(json!({ "digest_frequency": word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(profile);
        let mut manage = COMMENTER.to_vec();
        manage.push("administer users");
        let (_, manager) = account(app, "bg11p10-users", &manage).await;
        let chief = administrator(app).await;
        // One who may open the profile, and is not shown its fields.
        let mut open = COMMENTER.to_vec();
        open.push("access user profiles");
        let (_, opener) = account(app, "bg11p10-opens", &open).await;

        let listed = json!({
            "base_table": "item", "kinds": ["comment", "profile"],
            "filters": [{ "field": "fields.digest_frequency", "operator": "contains",
                          "value": null, "exposed": true }],
            "sorts": [{ "field": "fields.digest_frequency", "direction": "desc" }]
        });
        let id = gather(app, listed).await;
        let found = async |cookies: &str, value: &str| {
            let uri = format!("/api/v1/query/{id}/execute?fields.digest_frequency={value}");
            let answer = page(app, cookies, &uri).await;
            let total: Value = serde_json::from_str(&answer).unwrap();
            (total["total"].clone(), answer)
        };
        for cookies in ["", &s.outsider.1, &s.reader.1, &opener, &manager] {
            let miss = found(cookies, "qqqq").await;
            assert_eq!(miss.0, json!(0), "{miss:?}");
            if cookies != manager {
                assert_eq!(found(cookies, &word).await, miss, "the profile's");
            }
            if cookies != s.reader.1 {
                assert_eq!(found(cookies, &s.word).await, miss, "the comment's");
            }
        }
        for (cookies, value, row) in [
            (&manager, &word, profile),
            (&chief, &word, profile),
            (&chief, &s.word, s.comment),
        ] {
            let (total, rows) = found(cookies, value).await;
            assert_eq!(total, json!(1), "{rows}");
            assert!(rows.contains(&row.to_string()), "{rows}");
        }
    });
}

/// A comment whose stored fields are no object fails nobody's export: it is given
/// without fields, and the others as they are.
#[test]
fn a_comment_with_broken_fields_is_exported_with_the_others() {
    run_test(async {
        let app = shared_app().await;
        let made = secret_in(app, "shut").await;
        let who = made.reader.0;
        let mut broken = Vec::new();
        for fields in [json!("text"), json!(7), json!(null), json!(["shut"])] {
            let id = common::comments::Seed::new(made.host, who, "was here")
                .store(&app.db)
                .await;
            sqlx::query("UPDATE item SET type = $2, fields = $3 WHERE id = $1")
                .bind(id)
                .bind(&made.comments)
                .bind(fields)
                .execute(&app.db)
                .await
                .unwrap();
            broken.push(json!(id));
        }
        let export = get(app, &made.reader.1, "/user/data-export.json").await;
        assert_eq!(export.status, StatusCode::OK, "{}", export.html);
        let export = export.json();
        let mine = export["comments"].as_array().expect("the comments");
        assert_eq!(mine.len(), 2 + broken.len(), "{export}");
        for comment in mine {
            let given = comment.get("trovato:fields");
            let whole = !broken.contains(&comment["trovato:id"]);
            assert_eq!(given.is_some(), whole, "{comment}");
        }
        assert!(export.to_string().contains(&made.word), "{export}");
    });
}

/// Who may edit a comment is let into its form whether or not they may see the item it
/// is on: an author whose comment is on an item since unpublished, who may edit any
/// comment, and who administers comments. Nothing of that item is told, neither by the
/// form nor by where the save leads. Who may not edit gets the answer of a comment that
/// is not there.
#[test]
fn a_comment_is_edited_by_who_may_though_its_item_is_hidden() {
    run_test(async {
        let app = shared_app().await;
        let kind = comment_type(app, &[text("mood", "Mood")]).await;
        let host_name = host_type(app, Some(&kind)).await;
        let title = format!("Hidden{}", suffix());
        let host = host_of(app, &host_name, &title).await;
        let alias = format!("/secret-place-{}", suffix());
        sqlx::query("INSERT INTO url_alias (id, source, alias, created) VALUES ($1, $2, $3, 0)")
            .bind(Uuid::now_v7())
            .bind(format!("/item/{host}"))
            .bind(&alias)
            .execute(&app.db)
            .await
            .expect("name the item's address");
        let author = account(app, "bg11p10-author", COMMENTER).await;
        let any = &["access content", "edit any comment"];
        let any = account(app, "bg11p10-any", any).await;
        let chief = &["access content", "administer comments"];
        let chief = account(app, "bg11p10-chief", chief).await;
        let stranger = account(app, "bg11p10-other", COMMENTER).await;
        let made = say(app, &author.1, host, &[("body", "First"), ("mood", "calm")]).await;
        assert_eq!(made.status, StatusCode::SEE_OTHER, "{}", made.html);
        let id = stored(app, host).await[0].0;
        let edit = format!("/comment/{id}/edit");
        let state = async |host_status: i16, status: i16| {
            for (item, status) in [(host, host_status), (id, status)] {
                sqlx::query("UPDATE item SET status = $2 WHERE id = $1")
                    .bind(item)
                    .bind(status)
                    .execute(&app.db)
                    .await
                    .unwrap();
                app.state.items().invalidate(item);
            }
        };
        let told = [title.clone(), alias, host.to_string()];

        for (who, cookies, host_status, status) in [
            ("its author", &author.1, 0, 1),
            ("who edits any", &any.1, 0, 1),
            ("who edits any, held", &any.1, 0, 2),
            ("who edits any, held on an open item", &any.1, 1, 2),
            ("who administers", &chief.1, 0, 1),
        ] {
            state(host_status, status).await;
            // Where main's own form was.
            let from = get(app, cookies, &format!("/item/{id}/edit")).await;
            assert_eq!(from.location, edit, "{who}");
            let form = page(app, cookies, &edit).await;
            assert!(form.contains("calm"), "{who}: {form}");
            let refused = submit(
                app,
                cookies,
                &edit,
                "comment_edit",
                &edit,
                &[("body", ""), ("mood", "calm")],
            )
            .await;
            assert_eq!(refused.status, 422, "{who}: {}", refused.html);
            let word = format!("By {who}");
            let pairs = [("body", word.as_str()), ("mood", "calm")];
            let saved = submit(app, cookies, &edit, "comment_edit", &edit, &pairs).await;
            assert_eq!(saved.status, StatusCode::SEE_OTHER, "{who}: {}", saved.html);
            let kept = stored(app, host).await[0].2.clone();
            assert_eq!(kept["body"]["value"], word, "{who}");
            assert_eq!(kept["mood"], "calm", "{who}");
            let to = saved.location.split('#').next().unwrap();
            let after = page(app, cookies, to).await;
            let shown = host_status == 1;
            assert_eq!(form.contains(&title), shown, "{who}: {form}");
            assert_eq!(after.contains(&title), shown, "{who}: {after}");
            if !shown {
                assert!(after.contains("has been updated"), "{who}: {after}");
                for text in [&form, &refused.html, &saved.location, &after] {
                    for word in &told {
                        assert!(!text.contains(word), "{who}, {word}: {text}");
                    }
                }
            }
        }

        // Who may not edit it, and who may not see it.
        let missing = Uuid::now_v7();
        let none = get(app, &stranger.1, &format!("/comment/{missing}/edit")).await;
        assert_eq!(none.status, StatusCode::NOT_FOUND);
        let plain = |html: &str, id: Uuid| settled(&html.replace(&id.to_string(), "ID"), &[]);
        for (host_status, status) in [(0, 1), (1, 2), (0, 2)] {
            state(host_status, status).await;
            let shut = get(app, &stranger.1, &edit).await;
            assert_eq!(shut.status, StatusCode::NOT_FOUND);
            assert_eq!(plain(&shut.html, id), plain(&none.html, missing));
            let request = axum::http::Request::post(&edit)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&stranger.1))
                .body(axum::body::Body::from("body=Forged"))
                .unwrap();
            let shut = send(app, &stranger.1, request).await;
            assert_eq!(shut.status, StatusCode::NOT_FOUND);
            assert_eq!(plain(&shut.html, id), plain(&none.html, missing));
        }
        state(1, 1).await;
        let shut = get(app, &stranger.1, &edit).await;
        assert_eq!(shut.status, StatusCode::FORBIDDEN, "they see it");
    });
}

/// The words a search found in a comment are kept: its type has no field of the other
/// name a body goes by, which nobody is shown, and it was not asked about it. No search
/// finds a comment today, so this asks the check itself.
#[test]
fn a_found_comment_keeps_the_words_it_was_found_by() {
    run_test(async {
        let app = shared_app().await;
        let s = secret(app).await;
        let mut visitor = UserContext::anonymous();
        visitor.permissions = vec!["access content".to_string()];
        let found = trovato_kernel::search::SearchResult {
            id: s.comment,
            item_type: s.comments.clone(),
            title: String::new(),
            rank: 1.0,
            snippet: Some("I <mark>feel</mark>".to_string()),
            created: 0,
        };
        let shown = app
            .state
            .items()
            .filter_search_results(vec![found], &visitor)
            .await;
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].snippet.as_deref(), Some("I <mark>feel</mark>"));
    });
}
