#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Comments can have their own fields (BG11 part 10): a comment type is an item
//! type of the kind `comment`, a content type names the one its comments are
//! of, and what the type's fields hold is written, checked, shown and kept
//! from who may not see it as the fields of any other item are.
//!
//! Requires Postgres and Redis (the shared `TestApp`).
//!
//! Who may see and write such a field is `comment_fields_access_test`, and a field that
//! links to an item `comment_field_links_test`.

mod common;
#[path = "common/comment_fields.rs"]
mod fields;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use fields::*;
use serde_json::{Value, json};
use trovato_kernel::models::item_type::{CreateItemType, ItemType};
use uuid::Uuid;

/// The `<article>` of comment `id` on `html`.
fn article(html: &str, id: Uuid) -> &str {
    let start = html
        .find(&format!("id=\"comment-{id}\""))
        .unwrap_or_else(|| panic!("comment {id} must be on the page:\n{html}"));
    let end = html[start..]
        .find("</article>")
        .map_or(html.len(), |at| start + at);
    &html[start..end]
}

// =============================================================================
// A comment type without fields of its own
// =============================================================================

/// `html` from the first `from` to the end of the first `to` after it.
fn part<'a>(html: &'a str, from: &str, to: &str) -> &'a str {
    let start = html
        .find(from)
        .unwrap_or_else(|| panic!("no {from} in {html}"));
    let end = html[start..]
        .find(to)
        .unwrap_or_else(|| panic!("no {to} after {from}"));
    &html[start..start + end + to.len()]
}

/// Every page of a comment, for a type with no field of its own, is the HTML it
/// was before comment types had any, byte for byte: the fixtures under
/// `tests/fixtures/comment_html/` were written by the release before.
/// `UPDATE_COMMENT_HTML=1` writes them again, for a change that means to.
#[test]
fn a_comment_type_without_fields_gives_the_html_it_gave() {
    run_test(async {
        let app = shared_app().await;
        // The kernel's own type, and one like it that a content type names.
        let named = comment_type(app, &[]).await;
        for comments in [None, Some(named.as_str())] {
            let item_type = host_type(app, comments).await;
            let title = format!("bg11p10 host {}", suffix());
            let host = host_of(app, &item_type, &title).await;
            let (writer, cookies) = account(app, "bg11p10-plain", COMMENTER).await;
            let boss = administrator(app).await;
            let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
                .bind(writer)
                .fetch_one(&app.db)
                .await
                .unwrap();
            for body in ["First remark", "Second remark"] {
                let answer = say(app, &cookies, host, &[("subject", "Said"), ("body", body)]).await;
                assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
            }
            let first = stored(app, host).await[0].0;
            let reply = format!("/comment/reply/{host}/{first}");
            let answer = answer_to(app, &cookies, host, first, &[("body", "A reply")]).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);

            let nothing = [("subject", ""), ("body", "")];
            let refused = answer_to(app, &cookies, host, first, &nothing).await.html;
            let shown = [
                ("subject", "Mine"),
                ("body", "Before it is posted"),
                ("preview", "Preview"),
            ];
            let preview = answer_to(app, &cookies, host, first, &shown).await.html;
            let single = ("<div class=\"comment-page ", "</form>");
            let pages = [
                (
                    "thread",
                    page(app, &cookies, &format!("/item/{host}")).await,
                    ("<section class=\"comments\"", "comment-post.js"),
                ),
                (
                    "thread_anonymous",
                    page(app, "", &format!("/item/{host}")).await,
                    ("<section class=\"comments\"", "comment-post.js"),
                ),
                ("reply", page(app, &cookies, &reply).await, single),
                ("reply_refused", refused, single),
                ("reply_preview", preview, single),
                (
                    "edit",
                    page(app, &cookies, &format!("/comment/{first}/edit")).await,
                    single,
                ),
                (
                    "delete",
                    page(app, &boss, &format!("/comment/{first}/delete")).await,
                    single,
                ),
                (
                    "moderation",
                    page(app, &boss, &format!("/admin/content/comments/{first}/edit")).await,
                    ("<dl class=\"comment-meta\"", "</form>"),
                ),
            ];
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/comment_html");
            for (what, html, (from, to)) in pages {
                let got = settled(
                    part(&html, from, to),
                    &[(&title, "HOST"), (&name, "WRITER")],
                );
                let file = dir.join(format!("{what}.html"));
                if std::env::var_os("UPDATE_COMMENT_HTML").is_some() {
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(&file, &got).unwrap();
                }
                let before = std::fs::read_to_string(&file)
                    .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
                assert_eq!(got, before, "{what}, with comments of {comments:?}");
            }
        }
    });
}

/// The details of a 422: each field with its code.
fn codes(body: &Value) -> Vec<(String, String)> {
    body["details"]
        .as_array()
        .unwrap_or_else(|| panic!("a 422 lists its details: {body}"))
        .iter()
        .map(|d| {
            let of = |key: &str| d[key].as_str().unwrap_or_default().to_string();
            (of("field"), of("code"))
        })
        .collect()
}

/// An administrator makes a comment type, gives it a required whole number from
/// 1 to 5 and names it on a content type, all on the screens. The comment form
/// asks for it, refuses 6 beside it with everything typed kept, and saves 4,
/// which the thread and the API show.
#[test]
fn a_rating_added_in_the_admin_is_asked_checked_and_shown() {
    run_test(async {
        let app = shared_app().await;
        let boss = administrator(app).await;
        let comments = format!("bg11p10_c{}", suffix());
        forget_type(app, &comments);
        let host_name = host_type(app, None).await;

        // The type, made from the screen of the item types.
        let types = page(app, &boss, "/admin/structure/types").await;
        let add = "/admin/structure/types/add?kind=comment";
        assert!(
            types.replace("&#x2F;", "/").contains(add),
            "a link that adds a comment type: {types}"
        );
        let answer = submit(
            app,
            &boss,
            add,
            "content_type_form",
            "/admin/structure/types/add",
            &[
                ("kind", "comment"),
                ("label", "Review"),
                ("machine_name", &comments),
                ("description", "A review"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let types = page(app, &boss, "/admin/structure/types").await;
        assert!(types.contains(&format!("/admin/structure/types/{comments}/fields")));
        assert!(types.contains("Comment type"), "it is marked: {types}");
        let made = ItemType::find_by_type(&app.db, &comments)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(made.kind, "comment");

        // Its field, which may not be a file.
        let fields = format!("/admin/structure/types/{comments}/fields");
        let html = page(app, &boss, &fields).await;
        let form_id = format!("manage_fields_{comments}");
        let form = common::form_in(&html, &form_id).expect("the add field form");
        assert!(form.contains(r#"value="integer""#), "{form}");
        for kind in ["media", "page_builder"] {
            assert!(
                !form.contains(&format!(r#"value="{kind}""#)),
                "{kind}: {form}"
            );
        }
        let answer = submit(
            app,
            &boss,
            &fields,
            &form_id,
            &format!("{fields}/add"),
            &[
                ("label", "Rating"),
                ("name", "rating"),
                ("field_type", "integer"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let edit = format!("{fields}/rating/edit");
        // No comment is translated, so the choice is not there to make.
        let html = page(app, &boss, &edit).await;
        assert!(!html.contains("name=\"translated\""), "{html}");
        let answer = submit(
            app,
            &boss,
            &edit,
            "field_edit_form",
            &edit,
            &[
                ("label", "Rating"),
                ("required", "1"),
                ("cardinality", "1"),
                ("min", "1"),
                ("max", "5"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);

        // The content type that takes comments of it.
        let settings = format!("/admin/structure/types/{host_name}/edit");
        let html = page(app, &boss, &settings).await;
        let form = common::form_in(&html, "content_type_form").expect("the type form");
        assert!(form.contains(r#"name="comment_type""#), "{form}");
        assert!(form.contains(&format!(r#"value="{comments}""#)), "{form}");
        let answer = submit(
            app,
            &boss,
            &settings,
            "content_type_form",
            &settings,
            &[
                ("label", &host_name),
                ("title_label", "Title"),
                ("preview_mode", "optional"),
                ("comment_mode", "open"),
                ("comment_threading", "threaded"),
                ("comment_order", "oldest"),
                ("comment_per_page", "50"),
                ("comment_type", &comments),
                ("has_page", "1"),
                ("published_default", "1"),
            ],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let saved = ItemType::find_by_type(&app.db, &host_name)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.settings["comment_type"], json!(comments));

        // The form asks for it, after the comment.
        let host = host_of(app, &host_name, "bg11p10 rated").await;
        let (_, cookies) = account(app, "bg11p10-rate", COMMENTER).await;
        let html = page(app, &cookies, &format!("/item/{host}")).await;
        let form = common::form_in(&html, "comment_form").expect("the comment form");
        let at = |needle: &str| {
            form.find(needle)
                .unwrap_or_else(|| panic!("no {needle} in {form}"))
        };
        assert!(at(r#"name="body""#) < at(r#"name="rating""#));
        assert!(at(r#"name="rating""#) < at(r#"name="op""#));
        assert!(form.contains(r#"<label for="rating""#), "{form}");

        // 6 is refused, with everything typed kept.
        let typed = [("subject", "Good"), ("body", "I liked it"), ("rating", "6")];
        let answer = say(app, &cookies, host, &typed).await;
        let form = common::form_in(&answer.html, "comment_form")
            .unwrap_or_else(|| panic!("the form again: {}", answer.html));
        assert!(refused_beside(form, "rating"), "{form}");
        for kept in [r#"value="Good""#, "I liked it", r#"value="6""#] {
            assert!(form.contains(kept), "{kept} is kept: {form}");
        }
        assert!(stored(app, host).await.is_empty(), "nothing is saved");
        // So is none at all, on a form that asks.
        let answer = say(app, &cookies, host, &[("body", "Unrated"), ("rating", "")]).await;
        let form = common::form_in(&answer.html, "comment_form").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        // A preview saves nothing, and shows what would be.
        let shown = [
            ("body", "I liked it"),
            ("rating", "5"),
            ("preview", "Preview"),
        ];
        let preview = say(app, &cookies, host, &shown).await.html;
        let start = preview.find("comment--preview").expect("a preview");
        assert!(shows(&preview[start..], "Rating", "5"), "{preview}");
        assert!(stored(app, host).await.is_empty());

        let answer = say(
            app,
            &cookies,
            host,
            &[("body", "I liked it"), ("rating", "4")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let comment = &stored(app, host).await[0];
        assert_eq!((&comment.1, &comment.2["rating"]), (&comments, &json!(4)));
        let html = page(app, "", &format!("/item/{host}")).await;
        assert!(shows(article(&html, comment.0), "Rating", "4"), "{html}");
        let listed = page(app, "", &format!("/api/v1/item/{host}/comments")).await;
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["data"][0]["fields"], json!({ "rating": 4 }));
        let one = page(app, "", &format!("/api/v1/comment/{}", comment.0)).await;
        let one: Value = serde_json::from_str(&one).unwrap();
        assert_eq!(one["fields"], json!({ "rating": 4 }));
    });
}

/// The edit form, the reply page and the moderation form show the field and
/// save it, and an edit that leaves alone the rating an older comment never had
/// still saves.
#[test]
fn the_other_forms_show_and_save_the_field() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 forms").await;
        let (writer, cookies) = account(app, "bg11p10-forms", COMMENTER).await;
        let boss = administrator(app).await;
        let answer = say(app, &cookies, host, &[("body", "Before ratings")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER);
        let old = stored(app, host).await[0].0;
        app.state
            .content_types()
            .replace(
                &comments,
                &comments,
                None,
                comment_settings(&[rating(true)]),
            )
            .await
            .expect("add the rating");

        // An edit of the older comment.
        let edit = format!("/comment/{old}/edit");
        let html = page(app, &cookies, &edit).await;
        assert!(html.contains(r#"name="rating""#), "{html}");
        let pairs = [("subject", ""), ("body", "Still unrated"), ("rating", "")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let fields = &stored(app, host).await[0].2;
        assert_eq!(fields["body"]["value"], "Still unrated");
        assert!(fields.get("rating").is_none_or(Value::is_null), "{fields}");
        // So does the moderator's.
        let moderate = format!("/admin/content/comments/{old}/edit");
        let pairs = [
            ("subject", ""),
            ("body", "Moderated"),
            ("rating", ""),
            ("status", "1"),
        ];
        let answer = submit(
            app,
            &boss,
            &moderate,
            "comment_edit_form",
            &moderate,
            &pairs,
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        // And one through the API that says nothing of it.
        let uri = format!("/api/v1/comment/{old}");
        let answer = send_json(app, &cookies, "PUT", &uri, &json!({ "body": "By the API" })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);

        // A wrong value is refused on each, with what was typed kept.
        let pairs = [("body", "Typed again"), ("rating", "9")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let form = common::form_in(&answer.html, "comment_edit").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        assert!(
            form.contains("Typed again") && form.contains(r#"value="9""#),
            "{form}"
        );
        let pairs = [("body", "Typed again"), ("rating", "9"), ("status", "1")];
        let answer = submit(
            app,
            &boss,
            &moderate,
            "comment_edit_form",
            &moderate,
            &pairs,
        )
        .await;
        let form = common::form_in(&answer.html, "comment_edit_form").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        assert!(
            form.contains("Typed again") && form.contains(r#"value="9""#),
            "{form}"
        );

        // A right one is saved, and shown when the form opens again.
        let pairs = [("body", "Rated"), ("rating", "2")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        assert_eq!(stored(app, host).await[0].2["rating"], json!(2));
        let html = page(app, &boss, &moderate).await;
        let form = common::form_in(&html, "comment_edit_form").unwrap();
        assert_eq!(common::input_value_in(form, "rating").as_deref(), Some("2"));
        let pairs = [("body", "Rated"), ("rating", "3"), ("status", "1")];
        let answer = submit(
            app,
            &boss,
            &moderate,
            "comment_edit_form",
            &moderate,
            &pairs,
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        assert_eq!(stored(app, host).await[0].2["rating"], json!(3));
        // The moderation list says what the comment holds. Asked for its author
        // alone: the comments of other tests can fill the first page.
        let author: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(writer)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let list = page(app, &boss, &format!("/admin/content/comments?q={author}")).await;
        assert!(list.contains("Rated"), "{list}");

        // A reply.
        let html = page(app, &cookies, &format!("/comment/reply/{host}/{old}")).await;
        assert!(html.contains(r#"name="rating""#), "{html}");
        assert!(shows(article(&html, old), "Rating", "3"), "{html}");
        let answer = answer_to(app, &cookies, host, old, &[("body", "No"), ("rating", "0")]).await;
        let form = common::form_in(&answer.html, "comment_form").expect("the form again");
        assert!(refused_beside(form, "rating"), "{form}");
        assert_eq!(
            common::input_value_in(form, "parent_id"),
            Some(old.to_string()),
            "still a reply"
        );
        let answer = answer_to(
            app,
            &cookies,
            host,
            old,
            &[("body", "Yes"), ("rating", "1")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let reply = &stored(app, host).await[1];
        assert_eq!(reply.2["rating"], json!(1));
        assert_eq!(reply.2["parent"], json!(old));

        // What a comment leaves behind when its author goes holds nothing said.
        assert!(
            Box::pin(trovato_kernel::models::User::delete(&app.db, writer))
                .await
                .expect("erase the account")
        );
        let left = stored(app, host).await;
        assert_eq!(
            left.len(),
            1,
            "the reply went, what it answered stays: {left:?}"
        );
        assert_eq!(left[0].2["tombstone"], json!(true));
        assert!(left[0].2.get("rating").is_none(), "{left:?}");
    });
}

/// The JSON API takes the fields under `fields`, and refuses what the form
/// refuses with the same codes an item is refused with.
#[test]
fn the_api_takes_and_refuses_the_same_values() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[rating(true), text("place", "Place")]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 api").await;
        let (_, cookies) = account(app, "bg11p10-api", COMMENTER).await;
        let uri = format!("/api/v1/item/{host}/comments");
        let post = async |payload: Value| send_json(app, &cookies, "POST", &uri, &payload).await;

        for (payload, code) in [
            (json!({ "body": "x", "fields": { "rating": 6 } }), "max"),
            (json!({ "body": "x", "fields": { "rating": 0 } }), "min"),
            (json!({ "body": "x" }), "required"),
        ] {
            let answer = post(payload.clone()).await;
            assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
            let expected = ("rating".to_string(), code.to_string());
            assert!(codes(&answer.json()).contains(&expected), "{}", answer.html);
        }
        // A name that is no field, and what the kernel keeps for itself.
        for fields in [
            json!({ "rating": 3, "nothing": 1 }),
            json!({ "rating": 3, "tombstone": true }),
            json!({ "rating": 3, "parent": Uuid::now_v7() }),
            json!({ "rating": 3, "body": { "value": "other", "format": "full_html" } }),
        ] {
            let answer = post(json!({ "body": "kept", "fields": fields })).await;
            assert!(
                answer.status.is_client_error(),
                "{fields}: {} {}",
                answer.status,
                answer.html
            );
        }
        assert!(stored(app, host).await.is_empty());

        let answer = post(json!({ "body": "x", "fields": { "rating": 5, "place": "Rome" } })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let made = answer.json();
        let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(made["fields"], json!({ "rating": 5, "place": "Rome" }));
        for key in [
            "item_id",
            "parent_id",
            "author_id",
            "body",
            "body_html",
            "created",
            "changed",
        ] {
            assert!(made.get(key).is_some(), "{key} stays: {made}");
        }
        // An edit names what changes, and nothing else does.
        let one = format!("/api/v1/comment/{id}");
        let change = json!({ "body": "y", "fields": { "rating": 2 } });
        let answer = send_json(app, &cookies, "PUT", &one, &change).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert_eq!(
            answer.json()["fields"],
            json!({ "rating": 2, "place": "Rome" })
        );
        let change = json!({ "body": "y", "fields": { "rating": 7 } });
        let answer = send_json(app, &cookies, "PUT", &one, &change).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            codes(&answer.json()),
            [("rating".to_string(), "max".to_string())]
        );
        let change = json!({ "body": "y", "fields": { "tombstone": true } });
        let answer = send_json(app, &cookies, "PUT", &one, &change).await;
        assert!(answer.status.is_client_error(), "{}", answer.html);
        assert_eq!(stored(app, host).await[0].2["rating"], json!(2));

        // A comment of a type without fields has no `fields`.
        let plain = host_of(app, &host_type(app, None).await, "bg11p10 plain").await;
        let uri = format!("/api/v1/item/{plain}/comments");
        let answer = send_json(app, &cookies, "POST", &uri, &json!({ "body": "x" })).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert!(answer.json().get("fields").is_none(), "{}", answer.html);
        let uri = format!("/api/v1/item/{plain}/comments");
        for fields in [json!({ "rating": 1 }), json!("rating"), json!([1])] {
            let refused = json!({ "body": "x", "fields": fields });
            let answer = send_json(app, &cookies, "POST", &uri, &refused).await;
            assert!(answer.status.is_client_error(), "{}", answer.html);
        }
    });
}

/// A value whose shape is not that of its field's kind is refused however a comment is
/// written: by the API, which makes and changes one, by the save of an item that a tool
/// and a plugin use, and by an import. One that is stored already is no obstacle to an
/// edit that leaves it.
#[test]
fn a_value_of_another_kind_is_refused_however_a_comment_is_written() {
    run_test(async {
        let app = shared_app().await;
        let of = |name: &str, kind: &str, cardinality: i32| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": cardinality, "settings": {} })
        };
        let comments = comment_type(
            app,
            &[
                rating(false),
                of("weight", "Float", 1),
                of("sure", "Boolean", 1),
                of("seen", "Date", 1),
                of("mail", "Email", 1),
                of("laps", "Integer", -1),
                text("place", "Place"),
            ],
        )
        .await;
        let host = host_of(
            app,
            &host_type(app, Some(&comments)).await,
            "bg11p10 shapes",
        )
        .await;
        let (who, cookies) = account(app, "bg11p10-shape", COMMENTER).await;
        let uri = format!("/api/v1/item/{host}/comments");
        let good = json!({ "rating": 3, "weight": 2.5, "sure": true, "seen": "2026-12-31",
                           "mail": "ann@example.test", "laps": [1, 2], "place": "Rome" });
        let payload = json!({ "body": "x", "fields": good });
        let made = send_json(app, &cookies, "POST", &uri, &payload).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.html);
        let id: Uuid = made.json()["id"].as_str().unwrap().parse().unwrap();
        let one = format!("/api/v1/comment/{id}");

        for (name, values) in [
            (
                "rating",
                vec![
                    json!("many"),
                    json!("3"),
                    json!({ "a": 1 }),
                    json!(3.7),
                    json!([3]),
                    json!(true),
                    json!({ "value": "many" }),
                ],
            ),
            ("weight", vec![json!("heavy"), json!({ "a": 1 })]),
            ("sure", vec![json!("maybe"), json!(7)]),
            ("seen", vec![json!("yesterday"), json!(20_261_231)]),
            ("mail", vec![json!("ann"), json!(1)]),
            ("laps", vec![json!(1), json!([1, "two"])]),
            ("place", vec![json!(5), json!({ "a": "Rome" })]),
        ] {
            for value in values {
                let payload = json!({ "body": "x", "fields": { name: value } });
                for (method, to) in [("POST", &uri), ("PUT", &one)] {
                    let answer = send_json(app, &cookies, method, to, &payload).await;
                    let what = format!("{method} {payload}: {}", answer.html);
                    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{what}");
                    let expected = (name.to_string(), "shape".to_string());
                    assert!(codes(&answer.json()).contains(&expected), "{what}");
                    // A list, or one value, where the other is asked for is told of.
                    let said = match (name, value.is_array()) {
                        ("laps", false) => "takes a list of values",
                        ("rating", true) => "takes one value, not a list",
                        _ => "a value of this shape is not",
                    };
                    assert!(answer.html.contains(said), "{what}");
                }
            }
        }

        // The save of an item, which the tools and a plugin's own come through.
        let items = app.state.items();
        let save = async |fields: Value| {
            let change = serde_json::from_value(json!({ "fields": fields })).unwrap();
            items.update(id, change, &admin()).await
        };
        let mut all = stored(app, host).await.remove(0).2;
        all["rating"] = json!("many");
        let refused = save(all.clone()).await.expect_err("refused").to_string();
        assert!(refused.contains("whole number"), "{refused}");
        // An import.
        let late = Uuid::now_v7();
        let line = json!({ "type": "comment", "id": late, "item_id": host, "author_id": who,
                           "body": "x", "created": 1_420_070_400, "changed": 1_420_070_400,
                           "fields": { "rating": "many" } });
        let text = format!("{line}\n");
        let refused = trovato_kernel::import::import(&app.state, text.as_bytes(), false)
            .await
            .expect_err("refused")
            .to_string();
        assert!(refused.contains("whole number"), "{refused}");
        let kept = stored(app, host).await;
        assert_eq!(kept.len(), 1, "{kept:?}");
        for (name, value) in good.as_object().unwrap() {
            assert_eq!(kept[0].2[name], *value, "{kept:?}");
        }

        // What an older release stored stays, alone and in a list, when an edit
        // leaves it.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(id)
            .bind(json!({ "rating": "many", "laps": ["two", 1] }))
            .execute(&app.db)
            .await
            .unwrap();
        items.invalidate(id);
        let change = json!({ "body": "z", "fields": { "rating": "many", "laps": ["two", 4] } });
        for payload in [json!({ "body": "y" }), change] {
            let answer = send_json(app, &cookies, "PUT", &one, &payload).await;
            assert_eq!(answer.status, StatusCode::OK, "{payload}: {}", answer.html);
        }
        let kept = stored(app, host).await.remove(0).2;
        assert_eq!(
            (&kept["rating"], &kept["laps"]),
            (&json!("many"), &json!(["two", 4]))
        );
    });
}

// =============================================================================
// One type for each content type
// =============================================================================

/// Two content types whose comments are of two types show each their own
/// fields; naming another type changes the comments written from then on, and
/// the older ones stay as they are, readable and editable, in the same thread.
#[test]
fn each_content_type_has_its_own_comment_fields() {
    run_test(async {
        let app = shared_app().await;
        let rated = comment_type(app, &[rating(true)]).await;
        let placed = comment_type(app, &[text("place", "Place")]).await;
        let (first, second) = (
            host_type(app, Some(&rated)).await,
            host_type(app, Some(&placed)).await,
        );
        let one = host_of(app, &first, "bg11p10 one").await;
        let two = host_of(app, &second, "bg11p10 two").await;
        let (_, cookies) = account(app, "bg11p10-two", COMMENTER).await;
        for (host, has, not) in [(one, "rating", "place"), (two, "place", "rating")] {
            let html = page(app, &cookies, &format!("/item/{host}")).await;
            let form = common::form_in(&html, "comment_form").expect("the form");
            assert!(form.contains(&format!(r#"name="{has}""#)), "{form}");
            assert!(!form.contains(&format!(r#"name="{not}""#)), "{form}");
        }
        let answer = say(app, &cookies, one, &[("body", "Rated"), ("rating", "4")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let old = stored(app, one).await[0].0;

        let settings = json!({ "fields": [], "comment_mode": "open", "comment_type": placed });
        app.state
            .content_types()
            .replace(&first, &first, None, settings)
            .await
            .expect("name the other type");
        // A reply takes the type of the item now, not of what it answers.
        let answer = answer_to(
            app,
            &cookies,
            one,
            old,
            &[("body", "Placed"), ("place", "Oslo")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let kept = stored(app, one).await;
        assert_eq!((&kept[0].1, &kept[0].2["rating"]), (&rated, &json!(4)));
        assert_eq!((&kept[1].1, &kept[1].2["place"]), (&placed, &json!("Oslo")));
        let html = page(app, "", &format!("/item/{one}")).await;
        assert!(shows(article(&html, kept[0].0), "Rating", "4"), "{html}");
        assert!(shows(article(&html, kept[1].0), "Place", "Oslo"), "{html}");
        // The older one is edited as the type it is of.
        let edit = format!("/comment/{old}/edit");
        let pairs = [("body", "Rated again"), ("rating", "5")];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let kept = &stored(app, one).await[0];
        assert_eq!((&kept.1, &kept.2["rating"]), (&rated, &json!(5)));
    });
}

/// A content type names a comment type there is: a name of nothing, and one of
/// a type that is not a comment's, is refused where it is saved.
#[test]
fn a_name_that_is_no_comment_type_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let host_name = host_type(app, None).await;
        let other = host_type(app, None).await;
        let types = app.state.content_types();
        for wrong in ["bg11p10_nothing", other.as_str(), "", "Not A Name"] {
            let settings = json!({ "fields": [], "comment_type": wrong });
            let refused = types.replace(&host_name, &host_name, None, settings).await;
            if wrong.is_empty() {
                continue;
            }
            let said = format!("{:#}", refused.expect_err(wrong));
            assert!(
                said.contains(wrong) && said.contains("comment type"),
                "{said}"
            );
        }
        types
            .replace(
                &host_name,
                &host_name,
                None,
                json!({ "fields": [], "comment_type": "comment" }),
            )
            .await
            .expect("the kernel's own type");
    });
}

/// A field of a comment type has no name the comment form uses for itself, and
/// is not of a kind that holds files.
#[test]
fn a_field_a_comment_cannot_have_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[]).await;
        let types = app.state.content_types();
        for (name, kind) in [
            ("parent_id", "text"),
            ("status", "text"),
            ("subject", "text"),
            ("op", "text"),
            ("preview", "text"),
            ("body", "text"),
            ("tombstone", "boolean"),
            ("picture", "media"),
            ("attached", "file"),
        ] {
            let made = types
                .add_field_in_category(&comments, name, "A field", kind, None)
                .await;
            assert!(made.is_err(), "{name} of {kind} is refused");
        }
        types
            .add_field_in_category(&comments, "place", "Place", "text", None)
            .await
            .expect("another one is not");
    });
}

// =============================================================================
// Configuration, and the cost of a page
// =============================================================================

/// A comment type, its fields and the content type that names it go out in a
/// config export and into a clean site, and come out of that one the same.
#[test]
fn a_comment_type_survives_an_export_and_an_import() {
    run_test(async {
        use trovato_kernel::config_storage::DirectConfigStorage;
        use trovato_kernel::config_storage::yaml::{export_config, import_config};
        let (from, to) = tokio::join!(
            common::migrated_db::migrated_scratch_file_copy("bg11p10_from"),
            common::migrated_db::migrated_scratch_file_copy("bg11p10_to"),
        );
        let (first, second) = (from.pool().clone(), to.pool().clone());
        for (name, kind, settings) in [
            ("review", "comment", comment_settings(&[rating(true)])),
            (
                "book",
                "content",
                json!({ "fields": [], "comment_type": "review" }),
            ),
        ] {
            ItemType::upsert(
                &first,
                CreateItemType {
                    type_name: name.to_string(),
                    label: name.to_string(),
                    description: None,
                    has_title: Some(true),
                    title_label: Some("Subject".to_string()),
                    plugin: "core".to_string(),
                    settings: Some(settings),
                    kind: kind.to_string(),
                },
            )
            .await
            .expect("store the type");
        }
        // The kernel's own comment type has a field too.
        let own = comment_settings(&[text("place", "Place")]);
        sqlx::query("UPDATE item_type SET settings = $1 WHERE type = 'comment'")
            .bind(&own)
            .execute(&first)
            .await
            .unwrap();
        let (out, again) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let storage = DirectConfigStorage::new(first.clone());
        export_config(&storage, &first, out.path(), false)
            .await
            .expect("export");
        let storage = DirectConfigStorage::new(second.clone());
        import_config(&storage, &second, out.path(), false)
            .await
            .expect("import into a clean site");
        export_config(&storage, &second, again.path(), false)
            .await
            .expect("export again");
        let read = async |pool: &sqlx::PgPool, name: &str| -> (String, Value) {
            sqlx::query_as("SELECT kind, settings FROM item_type_of($1, $2)")
                .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                .bind(name)
                .fetch_one(pool)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"))
        };
        let mut told = Vec::new();
        for name in ["review", "book", "comment"] {
            let (before, after) = (read(&first, name).await, read(&second, name).await);
            let file = format!("item_type.{name}.yml");
            let text = |dir: &tempfile::TempDir| std::fs::read_to_string(dir.path().join(&file));
            told.push((name, before == after, text(&out).ok() == text(&again).ok()));
        }

        // A file that names a type nobody has is refused.
        let wrong = tempfile::tempdir().unwrap();
        let book = std::fs::read_to_string(out.path().join("item_type.book.yml")).unwrap();
        std::fs::write(
            wrong.path().join("item_type.book.yml"),
            book.replace("comment_type: review", "comment_type: nobody"),
        )
        .unwrap();
        let refused = import_config(&storage, &second, wrong.path(), false).await;
        let kept = read(&second, "book").await.1["comment_type"].clone();
        from.drop_at_exit();
        to.drop_at_exit();
        assert_eq!(told, ["review", "book", "comment"].map(|n| (n, true, true)));
        let said = format!("{:#}", refused.expect_err("no such comment type"));
        assert!(said.contains("nobody"), "{said}");
        assert_eq!(kept, json!("review"));
    });
}

/// Lists the statements sqlx runs.
#[derive(Clone, Default)]
struct Statements(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// The text of a statement: whole where the event has it, else its summary.
#[derive(Default)]
struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.record_str(field, &format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let text = matches!(field.name(), "summary" | "db.statement");
        if text && value.len() > self.0.len() {
            self.0 = value.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            let mut text = StatementText::default();
            event.record(&mut text);
            // Who refers to the item is asked once for each reference field of every type
            // in the database, which other tests add to and take from meanwhile.
            if !text
                .0
                .contains("WHERE (fields @> $1::jsonb OR fields @> $2::jsonb)")
            {
                self.0.lock().unwrap().push(text.0);
            }
        }
    }
}

/// Held by each test that counts statements, for as long as it does: they share an app,
/// and one would empty or fill its caches while another counts.
static COUNTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The page at `path` of `site` and the statements a GET of it runs with every
/// cache of the server empty.
///
/// Empty, because a cache one of the two compared reads finds full and the other
/// does not is one statement more for the other: an account made by any other
/// test clears every server's users, and a permission is read again after a
/// minute. The app hears no other test's clears ([`common::own_site`]), and those
/// of the caches the whole process shares find nothing to clear.
async fn read_cold(
    site: &common::own_site::OwnSite,
    cookies: &str,
    path: &str,
) -> (String, Vec<String>) {
    let (status, html, run) = send_cold(cookies, site.get(path)).await;
    assert_eq!(status, StatusCode::OK, "GET {path}");
    (html, run)
}

/// The answer to `request` and the statements it runs, as [`read_cold`] counts them.
async fn send_cold(cookies: &str, request: Request<Body>) -> (StatusCode, String, Vec<String>) {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;
    let app = common::own_site::host_app();
    common::scoped_subscribers_see_every_callsite();
    app.state.clear_local_caches().await;
    let statements = Statements::default();
    let subscriber = tracing_subscriber::registry().with(statements.clone());
    let answer = app
        .request_with_cookies(request, cookies)
        .with_subscriber(subscriber)
        .await;
    let status = answer.status();
    let bytes = to_bytes(answer.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let run = statements.0.lock().unwrap().clone();
    (status, String::from_utf8_lossy(&bytes).into_owned(), run)
}

/// The cookies of a new account of `site` that holds what a commenter does.
async fn commenter_of(site: &common::own_site::OwnSite) -> String {
    let app = common::own_site::host_app();
    let (name, password) = (common::owned_name("bg11p10-many"), "test-password-123");
    app.create_test_user(&name, password, &format!("{name}@example.com"))
        .await;
    sqlx::query("UPDATE users SET tenant_id = $2 WHERE name = $1")
        .bind(&name)
        .bind(site.tenant)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) SELECT r.id, p FROM roles r, \
         unnest($2::text[]) AS p WHERE r.tenant_id = $1 AND r.machine_name = 'authenticated' \
         ON CONFLICT DO NOTHING",
    )
    .bind(site.tenant)
    .bind(COMMENTER)
    .execute(&app.db)
    .await
    .unwrap();
    app.state.clear_local_caches().await;
    let login = Request::post("/user/login/json")
        .header(header::HOST, &site.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", common::test_ip_for(&name))
        .body(Body::from(
            json!({ "username": name, "password": password }).to_string(),
        ))
        .unwrap();
    let response = app.request(login).await;
    assert_eq!(response.status(), StatusCode::OK, "sign in on the site");
    common::extract_cookies(&response)
}

/// A filter of a gather of comments offers on each site the values of its own, whichever
/// site asked first, where the type and the gather are the network's.
#[test]
fn a_filter_of_comments_offers_the_values_of_its_own_site() {
    run_test(async {
        let app = common::own_site::host_app();
        let sites = [
            common::own_site::own_site("p10one").await,
            common::own_site::own_site("p10two").await,
        ];
        let comments = comment_type(app, &[text("place", "Place")]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let places = ["Ameland", "Borkum"];
        for (site, place) in sites.iter().zip(places) {
            let host = site.within(host_of(app, &host_name, "bg11p10 site")).await;
            sqlx::query(
                "INSERT INTO item (id, type, kind, title, fields, status, author_id, created, \
                                   changed, tenant_id, host_id, thread) \
                 SELECT gen_random_uuid(), $2, 1, '', $3, 1, author_id, 0, 0, tenant_id, id, '11' \
                 FROM item WHERE id = $1",
            )
            .bind(host)
            .bind(&comments)
            .bind(json!({ "place": place }))
            .execute(&app.db)
            .await
            .unwrap();
        }
        let definition = serde_json::from_value(json!({
            "base_table": "item", "item_type": comments, "kinds": ["comment"]
        }))
        .unwrap();
        let mut visitor = trovato_kernel::tap::UserContext::anonymous();
        visitor.permissions = vec!["access content".to_string()];
        for _ in 0..2 {
            for (site, place) in sites.iter().zip(places) {
                let offered = site.within(async {
                    let gather = app.state.gather();
                    let live = [trovato_kernel::models::stage::LIVE_STAGE_ID];
                    let access = gather.facet_access(&definition, &visitor, &live).await?;
                    gather
                        .fetch_distinct_values("fields.place", &comments, &access)
                        .await
                });
                assert_eq!(offered.await.unwrap().values, [place]);
            }
        }
    });
}

/// A page of 50 comments with fields, one of them a link to another item, runs
/// no more statements than one of 2, on the page and in the API.
#[test]
fn a_page_of_fifty_comments_reads_as_often_as_one_of_two() {
    run_test(async {
        let _counts = COUNTS.lock().await;
        let app = common::own_site::host_app();
        let site = common::own_site::own_site("p10many").await;
        let target_type = host_type(app, None).await;
        let link = json!({ "field_name": "about", "field_type": { "RecordReference": target_type },
                           "label": "About", "required": false, "cardinality": 1, "settings": {} });
        let comments = comment_type(app, &[rating(true), text("mood", "Mood"), link]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let cookies = commenter_of(&site).await;
        let mut hosts = Vec::new();
        for many in [2, 50] {
            let host = site.within(host_of(app, &host_name, "bg11p10 many")).await;
            let abouts = async |first: i32| {
                let mut made = Vec::new();
                for n in (first..many).step_by(4) {
                    let title = format!("bg11p10 about {n}");
                    made.push((n, site.within(host_of(app, &target_type, &title)).await));
                }
                made
            };
            let (a, b, c, d) = tokio::join!(abouts(0), abouts(1), abouts(2), abouts(3));
            // One by one: every comment writes its host.
            for (n, about) in [a, b, c, d].concat() {
                let id = common::comments::Seed::new(host, Uuid::nil(), "counted")
                    .store(&app.db)
                    .await;
                sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
                    .bind(id)
                    .bind(&comments)
                    .bind(json!({ "rating": n % 5 + 1, "mood": format!("m{n}"), "about": about }))
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
            hosts.push(host);
        }
        for uri in ["/item/{id}", "/api/v1/item/{id}/comments"] {
            for cookies in [cookies.as_str(), ""] {
                let of = |host: Uuid| uri.replace("{id}", &host.to_string());
                let (_, few) = read_cold(&site, cookies, &of(hosts[0])).await;
                let (html, many) = read_cold(&site, cookies, &of(hosts[1])).await;
                assert!(html.contains("m49") && html.contains("ating"), "{html}");
                assert_eq!(
                    html.contains("id=\"comment_form\""),
                    uri == "/item/{id}" && !cookies.is_empty(),
                    "who is signed in is offered the form: {html}"
                );
                assert!(!few.is_empty(), "the list sees them");
                assert!(
                    many.len() <= few.len(),
                    "{uri}: {} statements for 50, {} for 2: {many:#?} and {few:#?}",
                    many.len(),
                    few.len()
                );
            }
        }
    });
}

// =============================================================================
// What was typed, several values of it
// =============================================================================

/// Three values each of a line of text, a number and a choice of five.
fn several() -> Vec<Value> {
    let choices: Vec<Value> = ["ash", "beech", "cedar", "elm"]
        .iter()
        .map(|key| json!({ "key": key, "label": key.to_uppercase() }))
        .collect();
    vec![
        json!({ "field_name": "lines", "field_type": { "Text": { "max_length": null } },
                "label": "Lines", "required": false, "cardinality": -1, "settings": {} }),
        json!({ "field_name": "marks", "field_type": "Integer", "label": "Marks",
                "required": false, "cardinality": 3,
                "settings": { "constraints": { "min": 1, "max": 5 } } }),
        json!({ "field_name": "trees", "field_type": "List", "label": "Trees",
                "required": false, "cardinality": -1,
                "settings": { "allowed_values": choices } }),
    ]
}

/// What a visitor put in fields that hold several, `marks` holding a wrong one
/// when `wrong`.
fn put(wrong: bool) -> Vec<(&'static str, &'static str)> {
    vec![
        ("lines[0]", "one"),
        ("lines[1]", "two"),
        ("lines[2]", "three"),
        ("marks[0]", "4"),
        ("marks[1]", if wrong { "9" } else { "5" }),
        ("trees[]", "beech"),
        ("trees[]", "elm"),
    ]
}

/// `form` shows [`put`] again, with one more slot where another value fits, and
/// its "Add another" goes on from there.
async fn shows_put(app: &TestApp, cookies: &str, form: &str, wrong: bool, what: &str) {
    assert_eq!(
        typed(form, "lines"),
        ["one", "two", "three", ""],
        "{what}: {form}"
    );
    let second = if wrong { "9" } else { "5" };
    assert_eq!(typed(form, "marks"), ["4", second, ""], "{what}: {form}");
    assert_eq!(typed(form, "trees"), ["beech", "elm"], "{what}: {form}");
    let build = common::input_value_in(form, "_form_build_id").expect("a build id");
    let token = common::input_value_in(form, "_ajax_token").expect("a token for Add another");
    let request = Request::post("/system/ajax")
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-CSRF-Token", token)
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .body(Body::from(
            json!({ "form_build_id": build, "trigger": "add_lines", "values": {} }).to_string(),
        ))
        .unwrap();
    let answer = send(app, cookies, request).await;
    assert_eq!(answer.status, StatusCode::OK, "{what}: {}", answer.html);
    assert!(answer.html.contains("lines[4]"), "{what}: {}", answer.html);
}

/// A preview and a refusal show a field that holds several values with every one
/// that was typed: each slot of a repeating field and each ticked box, on a
/// comment's forms.
#[test]
fn a_comment_shown_again_keeps_several_values() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &several()).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 several").await;
        let (_, cookies) = account(app, "bg11p10-sev", COMMENTER).await;
        for (wrong, button) in [(false, Some(("preview", "1"))), (true, None)] {
            let mut pairs = put(wrong);
            pairs.push(("body", "Typed"));
            pairs.extend(button);
            let answer = say(app, &cookies, host, &pairs).await;
            assert!(!answer.status.is_redirection(), "wrong {wrong}: saved");
            let form = common::form_in(&answer.html, "comment_form").expect("the form again");
            let what = format!("a new comment, wrong {wrong}");
            shows_put(app, &cookies, form, wrong, &what).await;
            if wrong {
                assert!(refused_beside(form, "marks"), "{form}");
            }
        }
        assert!(stored(app, host).await.is_empty());

        // The same of an edit, whose comment holds fewer values.
        let answer = say(
            app,
            &cookies,
            host,
            &[("body", "First"), ("lines[0]", "old"), ("trees[]", "ash")],
        )
        .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let made = stored(app, host).await[0].0;
        let edit = format!("/comment/{made}/edit");
        let mut pairs = put(true);
        pairs.push(("body", "Typed"));
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let form = common::form_in(&answer.html, "comment_edit").expect("the form again");
        shows_put(app, &cookies, form, true, "an edit").await;
        // A value and a box taken away stay away.
        let pairs = [
            ("body", ""),
            ("subject", ""),
            ("lines[0]", ""),
            ("marks[0]", "9"),
        ];
        let answer = submit(app, &cookies, &edit, "comment_edit", &edit, &pairs).await;
        let form = common::form_in(&answer.html, "comment_edit").expect("the form again");
        assert_eq!(typed(form, "lines"), [""], "{form}");
        assert!(typed(form, "trees").is_empty(), "{form}");
    });
}

/// The same of an item's own forms, which draw their fields through the same
/// function.
#[test]
fn an_item_shown_again_keeps_several_values() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("bg11p10_i{}", suffix());
        forget_type(app, &name);
        app.state
            .content_types()
            .replace(&name, &name, None, json!({ "fields": several() }))
            .await
            .expect("register the type");
        let boss = administrator(app).await;
        let ids = regex::Regex::new(r#"<form id="([^"]+)""#).unwrap();
        for add in [
            format!("/item/add/{name}"),
            format!("/admin/content/add/{name}"),
        ] {
            for (wrong, button) in [(false, Some(("preview", "1"))), (true, None)] {
                let html = page(app, &boss, &add).await;
                let form_id = |html: &str| {
                    let mut ids = ids.captures_iter(html).map(|c| c[1].to_string());
                    ids.find(|id| {
                        common::form_in(html, id)
                            .unwrap()
                            .contains(r#"name="title""#)
                    })
                    .expect("the item's form")
                };
                let mut pairs = put(wrong);
                pairs.push(("title", "Typed"));
                pairs.extend(button);
                let answer = submit(app, &boss, &add, &form_id(&html), &add, &pairs).await;
                assert!(
                    !answer.status.is_redirection(),
                    "{add}, wrong {wrong}: saved"
                );
                let form = common::form_in(&answer.html, &form_id(&answer.html)).unwrap();
                let what = format!("{add}, wrong {wrong}");
                shows_put(app, &boss, form, wrong, &what).await;
            }
        }
    });
}

/// A group of boxes and the slots of a repeating field are each named by the
/// field's label, and described by what is said of it and what is wrong with it.
#[test]
fn a_group_of_controls_says_what_it_is_of() {
    run_test(async {
        let app = shared_app().await;
        let mut fields = several();
        // One tree more than it may hold.
        fields[2]["cardinality"] = json!(2);
        let comments = comment_type(app, &fields).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 groups").await;
        let (_, cookies) = account(app, "bg11p10-grp", COMMENTER).await;
        let wrong_mark = [("body", "Typed"), ("marks[0]", "9")];
        let wrong_trees = [
            ("body", "Typed"),
            ("trees[]", "ash"),
            ("trees[]", "elm"),
            ("trees[]", "cedar"),
        ];
        let mut forms = Vec::new();
        for (name, pairs) in [("trees", &wrong_trees[..]), ("marks", &wrong_mark[..])] {
            let answer = say(app, &cookies, host, pairs).await;
            let form = common::form_in(&answer.html, "comment_form").expect("the form again");
            forms.push((name, form.to_string()));
        }
        let divs = regex::Regex::new(r"(?s)<div\b[^>]*>").unwrap();
        for (name, form) in &forms {
            let labelled = format!(r#"aria-labelledby="label-{name}""#);
            let group = divs
                .find_iter(form)
                .map(|m| m.as_str())
                .find(|tag| tag.contains(r#"role="group""#) && tag.contains(&labelled))
                .unwrap_or_else(|| panic!("{name}: {form}"));
            assert!(
                group.contains(&format!(r#"aria-describedby="error-{name}""#)),
                "{name}: {form}"
            );
            for id in ["label", "error"] {
                let id = format!(r#"id="{id}-{name}""#);
                assert_eq!(form.matches(&id).count(), 1, "{id}: {form}");
            }
        }
        let form = &forms[1].1;
        let slot = regex::Regex::new(r#"(?s)<input[^>]*name="marks\[0\]"[^>]*>"#).unwrap();
        let slot = slot.find(form).expect("the slot").as_str();
        for said in [
            r#"aria-labelledby="label-marks""#,
            r#"aria-describedby="error-marks""#,
            r#"aria-invalid="true""#,
        ] {
            assert!(slot.contains(said), "{said}: {slot}");
        }
    });
}

/// A comment has no page, whatever a file or a form says of its type, so the
/// words of its added fields are in no search.
#[test]
fn a_comment_type_never_has_pages() {
    run_test(async {
        use trovato_kernel::config_storage::DirectConfigStorage;
        use trovato_kernel::config_storage::yaml::{export_config, import_config};
        let app = shared_app().await;
        let place = format!("place_{}", suffix());
        let comments = comment_type(app, &[text(&place, "Place")]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 pages").await;
        let (_, cookies) = account(app, "bg11p10-pag", COMMENTER).await;
        let word = format!("quokka{}", suffix());
        let has_page = async || -> Value {
            let held: Option<Value> =
                sqlx::query_scalar("SELECT settings -> 'has_page' FROM item_type_of($1, $2)")
                    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                    .bind(&comments)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            held.unwrap_or_default()
        };
        let types = app.state.content_types();
        let mut told = Vec::new();

        let (out, one) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let storage = DirectConfigStorage::new(app.db.clone());
        export_config(&storage, &app.db, out.path(), false)
            .await
            .expect("export");
        let file = format!("item_type.{comments}.yml");
        let good = std::fs::read_to_string(out.path().join(&file)).unwrap();
        assert!(good.contains("has_page: false"), "{good}");
        for (what, line) in [("without it", ""), ("with it on", "has_page: true")] {
            let changed = good.replace("has_page: false", line);
            std::fs::write(one.path().join(&file), changed).unwrap();
            import_config(&storage, &app.db, one.path(), false)
                .await
                .unwrap_or_else(|e| panic!("{what}: {e:#}"));
            types.reload_from_db().await.unwrap();
            told.push((format!("a file {what}"), has_page().await));
        }
        types
            .update(&comments, &comments, None, json!({ "has_page": true }))
            .await
            .expect("an update");
        told.push(("an update".to_string(), has_page().await));
        let mut settings = comment_settings(&[text(&place, "Place")]);
        settings["has_page"] = json!(true);
        types
            .replace(&comments, &comments, None, settings)
            .await
            .expect("a new definition");
        told.push(("a new definition".to_string(), has_page().await));
        assert!(
            told.iter().all(|(_, on)| *on == json!(false)),
            "a comment type has no pages: {told:?}"
        );

        let answer = say(app, &cookies, host, &[("body", "Said"), (&place, &word)]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        let made = stored(app, host).await[0].0;
        let found: bool = sqlx::query_scalar(
            "SELECT COALESCE(search_vector @@ plainto_tsquery('simple', $2), false) \
             FROM item WHERE id = $1",
        )
        .bind(made)
        .bind(&word)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(found, "a comment is searched by an entry of its own");
    });
}

/// A content item keeps showing what is stored under a name its type no longer
/// has, as it always has: only a comment's is withheld.
#[test]
fn a_content_items_value_without_a_field_is_shown_as_before() {
    run_test(async {
        let app = shared_app().await;
        let host_name = host_type(app, None).await;
        let host = host_of(app, &host_name, "bg11p10 leftover").await;
        let word = format!("left{}", suffix());
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(host)
            .bind(json!({ "gone": word }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(host);
        let html = page(app, "", &format!("/api/v1/item/{host}")).await;
        assert!(html.contains(&word), "{html}");
        // A gather of content and comments chooses content by a field the
        // comments do not have, and lists the comments where it only orders.
        let (_, cookies) = account(app, "bg11p10-left", COMMENTER).await;
        let answer = say(app, &cookies, host, &[("body", "Here")]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        // An administrator, whom such a gather lists both kinds to.
        let boss = administrator(app).await;
        let of = json!({ "field": "author_id", "operator": "is_not_null", "value": null });
        for (more, rows) in [
            (
                json!({ "sorts": [{ "field": "fields.gone", "direction": "asc" }] }),
                2,
            ),
            (
                json!({ "filters": [of, { "field": "fields.gone", "operator": "equals",
                                          "value": word }] }),
                1,
            ),
        ] {
            let mut made = json!({ "base_table": "item", "kinds": ["content", "comment"] });
            for (key, value) in more.as_object().unwrap() {
                made[key] = value.clone();
            }
            // Of this item and its comment alone.
            let ids: Vec<Uuid> = stored(app, host)
                .await
                .into_iter()
                .map(|c| c.0)
                .chain([host])
                .collect();
            let only = json!({ "field": "id", "operator": "in", "value": ids });
            match made["filters"].as_array_mut() {
                Some(filters) => filters.push(only),
                None => made["filters"] = json!([only]),
            }
            let id = gather(app, made).await;
            let html = page(app, &boss, &format!("/api/v1/query/{id}/execute")).await;
            let listed: Value = serde_json::from_str(&html).unwrap();
            assert_eq!(listed["total"], json!(rows), "{html}");
            assert!(html.contains(&word), "{html}");
        }
    });
}

/// Store a `full` lens of `comment_type` that draws `notes` with a separator and
/// keeps `empty` when nothing is in them.
async fn keep_empty(app: &TestApp, comment_type: &str, empty: &[&str]) {
    use trovato_kernel::display::{lens::LensConfig, store};
    let fields = app
        .state
        .content_types()
        .get(comment_type)
        .expect("the type")
        .fields;
    let mut drawn = vec![json!({ "field": "notes", "values": { "separator": " / " } })];
    drawn.extend(
        empty
            .iter()
            .map(|f| json!({ "field": f, "hide_empty": false })),
    );
    let config: LensConfig = serde_json::from_value(json!({ "fields": drawn })).unwrap();
    store::save(&app.db, comment_type, "full", &config, &fields)
        .await
        .expect("store the lens")
        .expect("a lens the fields allow");
    let (pool, name) = (app.db.clone(), comment_type.to_string());
    defer_cleanup(move || async move {
        let _ = store::delete(&pool, &name, "full").await;
    });
}

/// Several values of a field are drawn, each of them, wherever a comment is: in
/// the preview, in the thread and in the moderation list. A field left empty
/// is not drawn at all.
#[test]
fn every_value_of_a_field_is_drawn_and_an_empty_one_is_not() {
    run_test(async {
        let app = shared_app().await;
        let many = |name: &str, kind: Value| {
            json!({ "field_name": name, "field_type": kind, "label": name.to_uppercase(),
                    "required": false, "cardinality": -1, "settings": {} })
        };
        let comments = comment_type(
            app,
            &[
                many("marks", json!("Integer")),
                many("lines", json!({ "Text": { "max_length": null } })),
                many("days", json!("Date")),
                many("notes", json!("TextLong")),
                many("mails", json!("Email")),
                text("mood", "Mood"),
                json!({ "field_name": "story", "field_type": "TextLong", "label": "Story",
                        "required": false, "cardinality": 1, "settings": {} }),
            ],
        )
        .await;
        let host_name = host_type(app, Some(&comments)).await;
        let host = host_of(app, &host_name, "bg11p10 drawn").await;
        let mark = suffix();
        let (_, cookies) = account(app, "bg11p10-drawn", COMMENTER).await;
        let body = format!("Marked {mark}");
        let (first, second) = (format!("one <b>{mark}"), format!("two {mark}"));
        let pairs = [
            ("body", body.as_str()),
            ("marks[0]", "4"),
            ("marks[1]", "2"),
            ("marks[2]", "3"),
            ("lines[0]", &first),
            ("lines[1]", &second),
            ("days[0]", "2026-12-30"),
            ("days[1]", "2026-12-31"),
            ("notes[0]", "Ash"),
            ("notes[1]", "Elm"),
            ("mails[0]", "a@example.com"),
            ("mails[1]", "b@example.com"),
            ("mood", ""),
            ("story", ""),
        ];
        let mut preview = pairs.to_vec();
        preview.push(("preview", "1"));
        let answer = say(app, &cookies, host, &preview).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let end = answer.html.find("<form").expect("the form after it");
        let previewed = answer.html[..end].to_string();
        let answer = say(app, &cookies, host, &pairs).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        // One stored before an empty text was kept as none.
        let id = stored(app, host).await[0].0;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(id)
            .bind(json!({ "mood": "", "story": { "value": " ", "format": "filtered_html" } }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(id);
        let thread = page(app, "", &format!("/item/{host}")).await;
        let boss = administrator(app).await;
        // Its own row, asked for by its text: the comments of other tests can
        // fill the first page of the list.
        let list = page(app, &boss, &format!("/admin/content/comments?q={mark}")).await;
        let row = list
            .split("<tr")
            .find(|row| row.contains(&format!("id=\"row-{id}\"")))
            .unwrap_or_else(|| panic!("the comment must be in the list: {list}"));
        for (what, html) in [
            ("the preview", previewed.as_str()),
            ("the thread", article(&thread, id)),
            ("the moderation list", row),
        ] {
            for (label, values) in [
                ("MARKS", "4, 2, 3".to_string()),
                ("LINES", format!("one &lt;b&gt;{mark}, two {mark}")),
                ("DAYS", "2026-12-30, 2026-12-31".to_string()),
                ("MAILS", "a@example.com, b@example.com".to_string()),
            ] {
                assert!(shows(html, label, &values), "{what}, {label}: {html}");
            }
            // Long texts each in a block of its own.
            let apart = words(html).split_whitespace().any(|word| word == "Ash");
            assert!(apart && html.contains("Elm"), "{what}: {html}");
            assert_eq!(html.matches("field__item").count(), 2, "{what}: {html}");
            for empty in ["Mood", "field-mood", "field-story"] {
                assert!(!html.contains(empty), "{what}, {empty}: {html}");
            }
        }
        // A lens that sets a separator has it between the texts, and one that
        // keeps an empty field draws its label, as it does for content.
        keep_empty(app, &comments, &["mood", "story"]).await;
        let thread = page(app, "", &format!("/item/{host}")).await;
        let html = article(&thread, id);
        for label in ["Mood", "Story"] {
            assert!(html.contains(&format!("{label}:")), "{label}: {html}");
        }
        assert!(words(html).contains("Ash / Elm"), "{html}");
        // A content page draws what it always drew: nothing of a list.
        let page_type = host_type(app, None).await;
        app.state
            .content_types()
            .replace(
                &page_type,
                &page_type,
                None,
                json!({ "fields": [many("marks", json!("Integer"))] }),
            )
            .await
            .unwrap();
        let item = host_of(app, &page_type, "bg11p10 content").await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({ "marks": [4, 2, 3] }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(item);
        let html = page(app, "", &format!("/item/{item}")).await;
        assert!(!html.contains("MARKS"), "{html}");
    });
}

/// A tag in a comment is drawn wherever the comment is, in an item that shows it
/// through a lens too, and one of a vocabulary its viewer may not read is not.
#[test]
fn a_comment_drawn_inside_an_item_shows_its_tags() {
    use trovato_kernel::display::{lens::LensConfig, store};
    run_test(async {
        let app = shared_app().await;
        let mark = suffix();
        let (words, theirs) = (format!("bg11p10_w{mark}"), format!("bg11p10_t{mark}"));
        sqlx::query(
            "INSERT INTO category (id, label, owner_type, owner_id) \
             VALUES ($1, 'Words', NULL, NULL), ($2, 'Theirs', 'nobodys_club', '1')",
        )
        .bind(&words)
        .bind(&theirs)
        .execute(&app.db)
        .await
        .unwrap();
        let (pool, made) = (app.db.clone(), vec![words.clone(), theirs.clone()]);
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE kind = 2 AND category_id = ANY($1)",
                "DELETE FROM category WHERE id = ANY($1)",
            ] {
                let _ = sqlx::query(sql).bind(&made).execute(&pool).await;
            }
        });
        let mut tags = Vec::new();
        for (category, label) in [(&words, "Regattas"), (&theirs, "Mutiny")] {
            let tag = trovato_kernel::models::Tag::create(
                &app.db,
                trovato_kernel::models::CreateTag {
                    category_id: category.clone(),
                    label: format!("{label} {mark}"),
                    description: None,
                    slug: None,
                    weight: Some(0),
                    parent_ids: None,
                },
            )
            .await
            .expect("make a tag");
            tags.push(tag.id);
        }
        let of = |name: &str, category: &str| {
            json!({ "field_name": name, "field_type": { "CategoryReference": category },
                    "label": name, "required": false, "cardinality": -1, "settings": {} })
        };
        let comments = comment_type(app, &[of("topics", &words), of("whispers", &theirs)]).await;
        let host = host_of(
            app,
            &host_type(app, Some(&comments)).await,
            "bg11p10 tagged",
        )
        .await;
        let (who, _) = account(app, "bg11p10-tags", COMMENTER).await;
        let id = common::comments::Seed::new(host, who, "in my words")
            .store(&app.db)
            .await;
        sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
            .bind(id)
            .bind(&comments)
            .bind(json!({ "topics": [tags[0]], "whispers": [tags[1]] }))
            .execute(&app.db)
            .await
            .unwrap();
        // An item that quotes the comment, whole.
        let quoting = host_type(app, None).await;
        let quote = json!({ "field_name": "quote", "field_type": { "RecordReference": comments },
                            "label": "Quote", "required": false, "cardinality": 1, "settings": {} });
        app.state
            .content_types()
            .replace(&quoting, &quoting, None, json!({ "fields": [quote] }))
            .await
            .unwrap();
        let fields = app.state.content_types().get(&quoting).unwrap().fields;
        let config: LensConfig = serde_json::from_value(json!({ "fields": [
            { "field": "quote", "look": "reference_lens", "settings": { "lens": "full" } }
        ] }))
        .unwrap();
        store::save(&app.db, &quoting, "full", &config, &fields)
            .await
            .expect("store the lens")
            .expect("a lens the fields allow");
        let (pool, name) = (app.db.clone(), quoting.clone());
        defer_cleanup(move || async move {
            let _ = store::delete(&pool, &name, "full").await;
        });
        let item = host_of(app, &quoting, "bg11p10 quotes").await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({ "quote": id }))
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(item);
        let thread = page(app, "", &format!("/item/{host}")).await;
        let quoted = page(app, "", &format!("/item/{item}")).await;
        for (what, html) in [("the thread", article(&thread, id)), ("the item", &quoted)] {
            assert!(html.contains("in my words"), "{what}: {html}");
            assert!(html.contains(&format!("Regattas {mark}")), "{what}: {html}");
            assert!(!html.contains("Mutiny"), "{what}: {html}");
        }
    });
}

/// An item drawn inside a page through a lens shows its tags, with the same statements
/// for one as for three, and not one its reader may not see. A page that shows of the
/// item its label alone reads none, whatever the item holds.
#[test]
fn a_page_reads_the_tags_of_an_item_only_to_draw_them() {
    use trovato_kernel::display::{lens::LensConfig, store};
    run_test(async {
        let _counts = COUNTS.lock().await;
        let app = common::own_site::host_app();
        let site = common::own_site::own_site("p10tags").await;
        let mark = suffix();
        let (words, theirs) = (format!("bg11p10_v{mark}"), format!("bg11p10_u{mark}"));
        sqlx::query(
            "INSERT INTO category (id, label, owner_type, owner_id, tenant_id) \
             VALUES ($1, 'Words', NULL, NULL, $3), ($2, 'Theirs', 'nobodys_club', '1', $3)",
        )
        .bind(&words)
        .bind(&theirs)
        .bind(site.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let (pool, made) = (app.db.clone(), vec![words.clone(), theirs.clone()]);
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE kind = 2 AND category_id = ANY($1)",
                "DELETE FROM category WHERE id = ANY($1)",
            ] {
                let _ = sqlx::query(sql).bind(&made).execute(&pool).await;
            }
        });
        let mut tags = Vec::new();
        for (category, label) in [
            (&words, "Regattas"),
            (&words, "Tides"),
            (&words, "Winds"),
            (&theirs, "Mutiny"),
        ] {
            let tag = trovato_kernel::models::CreateTag {
                category_id: category.clone(),
                label: format!("{label} {mark}"),
                description: None,
                slug: None,
                weight: Some(0),
                parent_ids: None,
            };
            let made = trovato_kernel::models::Tag::create(&app.db, tag);
            let tag = site.within(made).await;
            tags.push(tag.expect("make a tag").id);
        }
        let field = |name: &str, kind: Value, many: i32| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": many, "settings": {} })
        };
        let types = app.state.content_types();
        let quoted = host_type(app, None).await;
        let topics = field("topics", json!({ "CategoryReference": words }), -1);
        let whispers = field("whispers", json!({ "CategoryReference": theirs }), -1);
        let settings = json!({ "fields": [topics, whispers] });
        types
            .replace(&quoted, &quoted, None, settings)
            .await
            .unwrap();
        let quoting = host_type(app, None).await;
        let quote = field("quote", json!({ "RecordReference": quoted }), 1);
        let settings = json!({ "fields": [quote] });
        types
            .replace(&quoting, &quoting, None, settings)
            .await
            .unwrap();
        let inner = site.within(host_of(app, &quoted, "bg11p10 quoted")).await;
        let outer = site.within(host_of(app, &quoting, "bg11p10 quotes")).await;
        let hold = async |item: Uuid, fields: Value| {
            sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
                .bind(item)
                .bind(fields)
                .execute(&app.db)
                .await
                .unwrap();
        };
        hold(outer, json!({ "quote": inner })).await;
        // A lens is its own site's, and goes with it.
        let shown = async |item_type: &str, fields: Value| {
            let config: LensConfig = serde_json::from_value(json!({ "fields": fields })).unwrap();
            let definitions = types.get(item_type).unwrap().fields;
            let stored = store::save(&app.db, item_type, "full", &config, &definitions);
            site.within(stored)
                .await
                .expect("store the lens")
                .expect("a lens the fields allow");
        };
        let label = |field: &str| json!({ "field": field, "look": "category_label" });
        shown(&quoted, json!([label("topics"), label("whispers")])).await;
        for (look, settings, drawn) in [
            ("reference_label", json!({}), false),
            ("reference_lens", json!({ "lens": "full" }), true),
        ] {
            let quote = json!({ "field": "quote", "look": look, "settings": settings });
            shown(&quoting, json!([quote])).await;
            let mut runs = Vec::new();
            for held in [0, 1, 3] {
                hold(
                    inner,
                    json!({ "topics": tags[..held], "whispers": [tags[3]] }),
                )
                .await;
                let (html, run) = read_cold(&site, "", &format!("/item/{outer}")).await;
                assert!(html.contains("bg11p10 quote"), "{html}");
                assert!(!html.contains("Mutiny"), "{look}: {html}");
                for (n, tag) in ["Regattas", "Tides", "Winds"].iter().enumerate() {
                    let shown = html.contains(&format!("{tag} {mark}"));
                    assert_eq!(shown, drawn && n < held, "{look}, {tag} of {held}: {html}");
                }
                runs.push(run);
            }
            // With no topic there is a whisper to ask about, so each has the batch.
            assert_eq!(runs[1].len(), runs[2].len(), "{look}: {runs:#?}");
            if !drawn {
                assert_eq!(runs[0].len(), runs[2].len(), "{look}: {runs:#?}");
                hold(inner, json!({})).await;
                let (_, none) = read_cold(&site, "", &format!("/item/{outer}")).await;
                assert_eq!(none.len(), runs[2].len(), "{look}: {none:#?} {runs:#?}");
            }
        }
    });
}

/// A form shown again reads the titles of what was posted with as many statements for
/// many as for a few, however often one is named.
#[test]
fn a_form_shown_again_reads_every_title_at_once() {
    run_test(async {
        let _counts = COUNTS.lock().await;
        let app = common::own_site::host_app();
        let site = common::own_site::own_site("p10again").await;
        let target = host_type(app, None).await;
        let mark = suffix();
        let of = |name: &str, kind: Value| {
            json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
                    "cardinality": -1, "settings": {} })
        };
        let near = of("near", json!({ "RecordReference": target }));
        let topics = of("topics", json!({ "RecordReference": "category_term" }));
        let comments = comment_type(app, &[rating(true), near, topics]).await;
        let host_name = host_type(app, Some(&comments)).await;
        let cookies = commenter_of(&site).await;
        let host = site.within(host_of(app, &host_name, "bg11p10 again")).await;
        let mut items = Vec::new();
        for n in 0..12 {
            let title = format!("bg11p10 near{mark} {n}.");
            items.push(site.within(host_of(app, &target, &title)).await);
        }
        let mut runs = Vec::new();
        for (many, terms) in [(2, 2), (12, 60)] {
            let html = {
                let (status, html, _) =
                    send_cold(&cookies, site.get(&format!("/item/{host}"))).await;
                assert_eq!(status, StatusCode::OK, "{html}");
                html
            };
            let mut body = encoded(
                common::form_fields(&html, "comment_form"),
                &[("body", "no rating")],
            );
            // Every item twice, and terms that are not there.
            for (n, item) in items[..many].iter().chain(&items[..many]).enumerate() {
                body.push_str(&format!("&near%5B{n}%5D={item}"));
            }
            for n in 0..terms {
                body.push_str(&format!("&topics%5B{n}%5D={}", Uuid::now_v7()));
            }
            let request = Request::post(format!("/api/v1/item/{host}/comments"))
                .header(header::HOST, &site.host)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&cookies))
                .body(Body::from(body))
                .unwrap();
            let (status, html, run) = send_cold(&cookies, request).await;
            assert!(status.is_client_error(), "{status}: {html}");
            for n in 0..many {
                let title = format!("near{mark} {n}.");
                assert!(html.contains(&title), "{title} of {many}: {html}");
            }
            runs.push(run);
        }
        assert_eq!(
            runs[0].len(),
            runs[1].len(),
            "{:#?}\nand\n{:#?}",
            runs[0],
            runs[1]
        );
    });
}

/// A comment type is put back with the permissions of the fields it loses, or not at
/// all: when they cannot be taken away, the type and the grants stay as they were, and
/// the next try does both.
#[test]
fn a_type_is_put_back_together_with_its_field_permissions() {
    use trovato_kernel::content::field_limits::permission;
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[text("mood", "Mood")]).await;
        let types = app.state.content_types();
        types
            .add_field(&comments, "note", "Note", "text")
            .await
            .unwrap();
        let grant = permission("view", &comments, "note");
        let (who, _) = account(app, "bg11p10-both", &[&grant]).await;
        let (boss, _) = account(app, "bg11p10-boss", &["administer site"]).await;
        let raw = common::tool_token(app, boss).await;
        let stop = format!("p10_{}", Uuid::now_v7().simple());
        let (pool, name) = (app.db.clone(), stop.clone());
        common::defer_cleanup(move || async move {
            let sql = format!("DROP FUNCTION IF EXISTS {name}() CASCADE");
            let _ = sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&pool).await;
        });
        for sql in [
            format!(
                "CREATE FUNCTION {stop}() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'no revoke now'; END $$"
            ),
            format!(
                "CREATE TRIGGER {stop} BEFORE DELETE ON role_permissions FOR EACH ROW \
                 WHEN (OLD.permission = '{grant}') EXECUTE FUNCTION {stop}()"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .unwrap();
        }
        let restore = async || {
            let input = json!({ "content_type": comments });
            common::call_tool(app, &raw, "content_type_restore", input).await
        };
        // The type's own copy, the grant, and what the account may do.
        let state = async || {
            let (own, granted): (bool, bool) = sqlx::query_as(
                "SELECT EXISTS (SELECT 1 FROM site_item_type WHERE type = $1), \
                 EXISTS (SELECT 1 FROM role_permissions WHERE permission = $2)",
            )
            .bind(&comments)
            .bind(&grant)
            .fetch_one(&app.db)
            .await
            .unwrap();
            let user = app.state.users().find_by_id(who).await.unwrap().unwrap();
            let may = app
                .state
                .permissions()
                .user_permissions(&user)
                .await
                .unwrap();
            (own, granted, may.contains(&grant))
        };
        assert_eq!(state().await, (true, true, true));
        let (status, told) = restore().await;
        assert!(status.is_server_error(), "{status} {told}");
        assert_eq!(state().await, (true, true, true));

        let sql = format!("DROP FUNCTION {stop}() CASCADE");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&app.db)
            .await
            .unwrap();
        let (status, told) = restore().await;
        assert_eq!(status, StatusCode::OK, "{told}");
        assert_eq!(state().await, (false, false, false));
    });
}

/// Putting a comment type back that is refused takes no permission away.
#[test]
fn a_type_that_is_not_put_back_keeps_its_field_permissions() {
    use trovato_kernel::content::field_limits::permission;
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[text("mood", "Mood")]).await;
        let types = app.state.content_types();
        types.delete_field(&comments, "mood").await.unwrap();
        for (name, kind) in [("mood", "link"), ("note", "text")] {
            types.add_field(&comments, name, name, kind).await.unwrap();
        }
        types.delete_field(&comments, "mood").await.unwrap();
        let grant = permission("view", &comments, "note");
        let (who, _) = account(app, "bg11p10-grant", &[&grant]).await;
        let (boss, _) = account(app, "bg11p10-boss", &["administer site"]).await;
        let raw = common::tool_token(app, boss).await;
        let input = json!({ "content_type": comments });
        let (status, told) = common::call_tool(app, &raw, "content_type_restore", input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{told}");
        let kept: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM role_permissions p JOIN user_roles u USING (role_id) \
             WHERE u.user_id = $1 AND p.permission = $2)",
        )
        .bind(who)
        .bind(&grant)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(kept, "the refused restore took {grant}");
    });
}
