// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A file that a translation uses is served by the rule of the item it
//! translates (BG167), on the sites and by the people of `media_serving_test`.
//!
//! Requires Postgres and Redis, and the built plugins.

mod common;
mod media_serving_site;

use axum::http::StatusCode;
use common::run_test;
use media_serving_site::*;
use serde_json::json;
use trovato_kernel::group::MemberState;
use trovato_kernel::models::ItemType;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

/// A file only a published translation uses, in a field or in its text, is
/// served to exactly who is served a file its original uses: whoever may view
/// the original, by its own status, stage, group and the plugins' votes. A
/// removed translation opens nothing, nor does one of an item taken down.
#[test]
fn a_translations_file_is_served_to_the_readers_of_its_original() {
    run_test(async {
        use trovato_kernel::file::{FileStatus, MediaScope};
        for app in [plain_site(), voting_site()] {
            let people = people(app).await;
            let uploader = people[&Viewer::Uploader].0;
            let author = people[&Viewer::Author].0;
            let stage = common::create_test_stage(app, "bg167").await;
            let mut group = None;
            for (what, item_type, by, published, on) in [
                ("published", PAGE, author, true, LIVE_STAGE_ID),
                ("a draft", PAGE, author, false, LIVE_STAGE_ID),
                ("a group's post", POST, Uuid::nil(), true, LIVE_STAGE_ID),
                ("on an internal stage", PAGE, Uuid::nil(), true, stage),
            ] {
                let its = upload(app, uploader).await;
                let translated = [
                    ("a field", upload(app, uploader).await),
                    ("text", upload(app, uploader).await),
                ];
                let page = create(app, item_type, by, published, on, shows(&its)).await;
                if item_type == POST {
                    let of = in_private_group(app, page).await;
                    app.state
                        .groups()
                        .add_member(of, people[&Viewer::Member].0, MemberState::Active)
                        .await
                        .expect("a member");
                    group = Some(of);
                }
                // Every viewer at once, each answer alone, in the order of `VIEWERS`.
                let answers = async |file: &Uploaded| {
                    let mut asked = tokio::task::JoinSet::new();
                    for viewer in VIEWERS {
                        let (url, cookies) = (file.url(), people[&viewer].1.clone());
                        asked.spawn(async move {
                            let (status, cache, _) = ask(app, &url, &cookies).await;
                            (viewer, status, cache)
                        });
                    }
                    let mut out = asked.join_all().await;
                    out.sort_by_key(|(viewer, ..)| *viewer);
                    out
                };
                for (how, file) in &translated {
                    let alone = visited(app, file).await;
                    assert_eq!(alone, StatusCode::NOT_FOUND, "{what}, in {how}");
                }
                let items = app.state.items();
                let mut words = shows(&translated[0].1);
                let text = embeds(&translated[1].1);
                words
                    .as_object_mut()
                    .unwrap()
                    .extend(text.as_object().unwrap().clone());
                items
                    .save_translation(page, "it", "Tradotto", &words, &admin())
                    .await
                    .unwrap_or_else(|e| panic!("{what}: {e:#}"));
                let original = answers(&its).await;
                assert_eq!(
                    original[0].1 == StatusCode::OK,
                    what == "published",
                    "{what}: {original:?}"
                );
                let reader = signed_in(people[&Viewer::Reader].0, &[]);
                let scope = MediaScope::VisibleTo(
                    app.state
                        .items()
                        .media_viewer(&reader, &[LIVE_STAGE_ID])
                        .await,
                );
                for (how, file) in &translated {
                    let why = format!("{what}, in {how}");
                    assert!(owner_of(app, file).await.is_some(), "{why}");
                    assert_eq!(answers(file).await, original, "{why}");
                    // The count may say less than the rule, and never more.
                    assert_eq!(public_uses(app, file).await, 0, "{why}");
                    let name = &file.path.rsplit('/').next().unwrap()[33..];
                    let listed = app
                        .state
                        .files()
                        .list_filtered_media(
                            Some(FileStatus::Permanent),
                            None,
                            Some(name),
                            &scope,
                            "name",
                            5,
                            0,
                        )
                        .await
                        .unwrap();
                    assert_eq!(!listed.is_empty(), what == "published", "{why}: listed");
                    if what == "published" {
                        let row = items
                            .files_for_rows(&[file.id], &[page], str::to_string)
                            .await
                            .unwrap();
                        assert_eq!(row[&file.id].referenced_by, [page], "{why}");
                    }
                }
                if what == "published" {
                    for (published, status) in
                        [(false, StatusCode::NOT_FOUND), (true, StatusCode::OK)]
                    {
                        publish(app, page, published).await;
                        for (how, file) in &translated {
                            assert_eq!(visited(app, file).await, status, "{how}: {published}");
                            assert_eq!(served(app, file, &reader).await, published, "{how}");
                        }
                    }
                }
                items.delete_translation(page, "it").await.unwrap();
                for (how, file) in &translated {
                    let removed = answers(file).await;
                    let why = format!("{what}, in {how}: removed");
                    assert_eq!(removed[0].1, StatusCode::NOT_FOUND, "{why}");
                    assert_eq!(removed[1].1, StatusCode::NOT_FOUND, "{why}");
                    assert_eq!(removed[2].1, StatusCode::OK, "{why}: its uploader");
                }
            }
            assert!(group.is_some());
        }
    });
}

/// A photo of its own that a translation still holds, of a field made the same
/// in every language, is on no page: its file is refused, as the page shows
/// the original's. Turned back, it is served again. What the text links to
/// stays.
#[test]
fn a_value_a_translation_does_not_show_opens_no_file() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let name = format!("bg167_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let types = app.state.content_types();
        let fields = |each: bool| {
            json!({ "fields": [
                { "field_name": "field_image", "label": "Image", "field_type": "File",
                  "settings": { "translatable": each } },
                { "field_name": "field_body", "label": "Body", "field_type": "TextLong" }
            ]})
        };
        types
            .create(&name, "Photo page", None, fields(true))
            .await
            .expect("a type");
        let (photo, linked) = (upload(app, uploader).await, upload(app, uploader).await);
        let page = create(app, &name, Uuid::nil(), true, LIVE_STAGE_ID, json!({})).await;
        let words = json!({ "field_image": photo.id.to_string(),
                            "field_body": embeds(&linked)["field_body"] });
        let items = app.state.items();
        items
            .save_translation(page, "it", "Tradotto", &words, &admin())
            .await
            .unwrap();
        for each in [true, false, true] {
            types
                .replace(&name, "Photo page", None, fields(each))
                .await
                .expect("change the setting");
            let status = if each {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            assert_eq!(visited(app, &photo).await, status, "own in each: {each}");
            assert_eq!(visited(app, &linked).await, StatusCode::OK);
            let row = items
                .files_for_rows(&[photo.id], &[page], str::to_string)
                .await
                .unwrap();
            assert_eq!(row[&photo.id].referenced_by.is_empty(), !each);
        }
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(page)
            .execute(&app.db)
            .await
            .unwrap();
        ItemType::delete(&app.db, &name)
            .await
            .expect("the type goes");
    });
}

/// A translation takes a file from nobody: the uploader of one whose media
/// item is another's, used by the translation of a draft alone, still reads it.
/// And it opens none on another site.
#[test]
fn a_translation_takes_a_file_from_nobody_and_opens_it_nowhere_else() {
    run_test(async {
        use trovato_kernel::tenant_scope::{Scope, scope};
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        old_media(app, Uuid::nil(), &file).await;
        let theirs = signed_in(uploader, &[]);
        assert!(served(app, &file, &theirs).await);
        let page = create(app, PAGE, Uuid::nil(), false, LIVE_STAGE_ID, json!({})).await;
        let items = app.state.items();
        items
            .save_translation(page, "it", "Tradotto", &embeds(&file), &admin())
            .await
            .unwrap();
        assert!(served(app, &file, &theirs).await, "still theirs to read");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        publish(app, page, true).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);

        let there = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(there)
            .bind(format!("bg167_{}", there.simple()))
            .execute(&app.db)
            .await
            .unwrap();
        let elsewhere = Scope {
            tenant: there,
            network_host: false,
        };
        let visitor = visitor(app).await;
        assert!(!scope(elsewhere, served(app, &file, &visitor)).await);
    });
}
