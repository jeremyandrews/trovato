// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A file that a translation uses is served by the rule of the item it
//! translates (BG167), on the sites and by the people of `media_serving_test`,
//! whose time budget has no room for these tests. The shorter tests of such
//! files are there, where the sites are built anyway.
//!
//! Requires Postgres and Redis, and the built plugins.

mod common;
mod media_serving_site;

use axum::http::StatusCode;
use common::run_test;
use media_serving_site::*;
use serde_json::json;
use trovato_kernel::group::MemberState;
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
                            .files_for_rows(&[file.id], &[page], None, str::to_string)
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

/// A file that a draft of a translation names is kept, as one of a saved
/// translation is, and nobody who reads the item is served it before the words
/// are published.
#[test]
fn a_file_of_a_waiting_draft_is_kept_and_not_public() {
    run_test(async {
        use trovato_kernel::content::TranslationSave;
        use trovato_kernel::content::moderation::Request;
        let app = plain_site();
        let people = people(app).await;
        let page = create(
            app,
            PAGE,
            people[&Viewer::Author].0,
            true,
            LIVE_STAGE_ID,
            json!({}),
        )
        .await;
        let items = app.state.items();
        items
            .save_translation(page, "it", "Tradotto", &json!({}), &admin())
            .await
            .unwrap();
        let file = upload(app, people[&Viewer::Uploader].0).await;
        let words = shows(&file);
        let save = async |published: bool| {
            let save = TranslationSave {
                title: "Con una foto",
                fields: &words,
                asked: Request::Status(i16::from(published)),
                machine_draft: None,
                source: None,
                seen: Default::default(),
            };
            let (_, draft) = items
                .translate_with(page, "it", save, &admin())
                .await
                .unwrap();
            assert_eq!(draft, !published);
        };
        let open_to = async || {
            let mut open = Vec::new();
            for viewer in VIEWERS {
                let (status, ..) = ask(app, &file.url(), &people[&viewer].1).await;
                if status == StatusCode::OK {
                    open.push(viewer);
                }
            }
            open
        };
        save(false).await;
        let before = open_to().await;
        for reader in [Viewer::Reader, Viewer::Member, Viewer::Author] {
            assert!(!before.contains(&reader), "{before:?}");
        }
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);

        // Two days later cron looks for uploads that nothing uses. The site is
        // this binary's own, and the cutoff takes this file alone.
        sqlx::query("UPDATE file_managed SET created = created - 172800 WHERE id = $1")
            .bind(file.id)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.files().cleanup_temp_files(86_400).await.unwrap();
        let kept: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM file_managed WHERE id = $1)")
                .bind(file.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(kept, "the draft's file is still there");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);

        save(true).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK, "published");
        assert!(open_to().await.contains(&Viewer::Reader));
    });
}

/// The files that `trovato import` brings with a language follow the same rules:
/// one of words that are off the site, of a past version of them, or of a draft
/// beside them opens to no reader, and one of the published words does.
#[test]
fn a_file_of_imported_words_is_public_when_they_are() {
    run_test(async {
        let app = plain_site();
        let people = people(app).await;
        let author = people[&Viewer::Author].0;
        let page = create(app, PAGE, author, true, LIVE_STAGE_ID, json!({})).await;
        let mut files = Vec::new();
        for _ in 0..4 {
            files.push(upload(app, people[&Viewer::Uploader].0).await);
        }
        let [old, first, now, kept] = files.try_into().ok().unwrap();
        let mut both = shows(&now);
        both.as_object_mut()
            .unwrap()
            .extend(embeds(&kept).as_object().unwrap().clone());
        let it = Uuid::now_v7();
        let words = |status: i16, changed: i64, fields: serde_json::Value| {
            json!({"type": "translation", "id": it, "item_id": page, "language": "it",
                   "title": "Tradotto", "author_id": author, "created": 1_500_000_000,
                   "changed": changed, "status": status, "fields": fields})
        };
        let import = async |line: serde_json::Value| {
            let line = line.to_string();
            let report = trovato_kernel::import::import(&app.state, line.as_bytes(), false).await;
            assert_eq!(report.expect("imports").changes(), 1);
        };
        import(words(0, 1_600_000_000, shows(&first))).await;
        import(
            json!({"type": "revision", "id": Uuid::now_v7(), "item_id": it,
                      "author_id": author, "title": "Prima", "created": 1_500_000_000,
                      "fields": shows(&old)}),
        )
        .await;
        assert_eq!(visited(app, &first).await, StatusCode::NOT_FOUND);
        assert!(owner_of(app, &first).await.is_some());

        import(words(1, 1_700_000_000, both)).await;
        for (file, status) in [
            (&old, StatusCode::NOT_FOUND),
            (&first, StatusCode::NOT_FOUND),
            (&now, StatusCode::OK),
            (&kept, StatusCode::OK),
        ] {
            assert_eq!(visited(app, file).await, status);
        }

        import(json!({"type": "delete", "kind": "translation", "id": it})).await;
        for file in [&now, &kept] {
            assert_eq!(visited(app, file).await, StatusCode::NOT_FOUND);
        }
    });
}
