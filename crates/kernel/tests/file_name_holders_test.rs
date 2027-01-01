// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A file whose stored name holds a space, brackets or letters outside ASCII
//! (`IMG_2459 (1).jpg`, `café (2).jpg`, `写真 1.jpg`) is read from the text
//! that embeds its address (BG83h) as one of an ordinary name is.
//!
//! Every holder of text (a content item, a translation, a comment, a tag, a
//! tile and an open stage revision of a Live item), saved through the service
//! its form saves through, gives such a file its media item and writes the
//! `item_reference` row from the holder to it, whether the text names it
//! plainly (`/files/…/IMG_2459 (1).jpg`) or percent-encoded in an attribute
//! (`<img src="/files/…/IMG_2459%20(1).jpg">`). And erasing the person who
//! uploaded such files takes their addresses out of another person's text,
//! leaving every other byte of it, and that text's other files, as they were.
//!
//! On the sites of `media_serving_test` (`media_serving_site`), a scratch
//! database of this target's own. Every row and byte a test makes is removed
//! when it ends.
//!
//! Requires Postgres and Redis.

mod common;
mod media_serving_site;

use common::{TestApp, defer_cleanup, run_test};
use media_serving_site::{PAGE, account, admin, create, no_change, plain_site};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItemType, ItemType, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The name of the file every holder test embeds.
const NAME: &str = "IMG_2459 (1).jpg";

/// The names of the erased person's files, and of the other person's file.
const CAFE: &str = "café (2).jpg";
const PHOTO: &str = "写真 1.jpg";
const KEEP: &str = "keep me.jpg";

/// A file stored under `bg83h/{unique}/`, by a row of `file_managed`.
struct Stored {
    id: Uuid,
    /// The storage key: what follows `local://` and `/files/`.
    path: String,
}

impl Stored {
    /// Its address as a text names it plainly.
    fn plain(&self) -> String {
        format!("/files/{}", self.path)
    }

    /// Its address percent-encoded, as an editor writes it in `src`.
    fn encoded(&self) -> String {
        format!("/files/{}", percent_encoded(&self.path))
    }

    fn uri(&self) -> String {
        format!("local://{}", self.path)
    }
}

/// `path` with every byte but the unreserved ones, `/` and brackets
/// percent-encoded. An ordinary name is its own encoding.
fn percent_encoded(path: &str) -> String {
    let mut out = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()
}

/// A stored image named `name` of `owner`'s, in a directory of its own: its
/// row and bytes go when the test ends, and so does the media item a save
/// gives it.
async fn stored(app: &TestApp, owner: Uuid, name: &str) -> Stored {
    let (id, path) = (Uuid::now_v7(), format!("bg83h/{}/{name}", suffix()));
    let uri = format!("local://{path}");
    let bytes = b"\xFF\xD8\xFF\xE0 bg83h not really a jpeg";
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed, tenant_id) \
         VALUES ($1, $2, $3, $4, 'image/jpeg', $5, 1, 1, 1, $6)",
    )
    .bind(id)
    .bind(owner)
    .bind(name)
    .bind(&uri)
    .bind(i64::try_from(bytes.len()).unwrap())
    .bind(DEFAULT_TENANT_ID)
    .execute(&app.db)
    .await
    .expect("store the file's row");
    let (db, files) = (app.db.clone(), app.state.files().clone());
    let kept = uri.clone();
    defer_cleanup(move || async move {
        let media: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
                .bind(id)
                .fetch_optional(&db)
                .await
                .unwrap_or_default();
        let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
        if let Some(Some(media)) = media {
            forget(&db, media).await;
        }
        let _ = files.storage().delete(&kept).await;
    });
    app.state
        .files()
        .storage()
        .write(&uri, bytes)
        .await
        .expect("store the file's bytes");
    Stored { id, path }
}

/// Delete item `id` with its translations and comments.
async fn forget(db: &sqlx::PgPool, id: Uuid) {
    let _ = sqlx::query(common::comments::REMOVE_ON)
        .bind(id)
        .execute(db)
        .await;
    common::remove_translations(db, id).await;
    let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .execute(db)
        .await;
    let _ = sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(db)
        .await;
}

/// Remove item `id`, and what hangs on it, when the test ends.
fn forget_on_exit(app: &TestApp, id: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move { forget(&db, id).await });
}

/// An account of the test's own, removed when it ends (when it is still there).
async fn person(app: &TestApp) -> Uuid {
    let id = account(app).await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// A published Live page of `author`'s with `fields`, saved through
/// `ItemService` as its form saves it, removed when the test ends.
async fn page(app: &TestApp, author: Uuid, fields: Value) -> Uuid {
    let id = create(app, PAGE, author, true, LIVE_STAGE_ID, fields).await;
    forget_on_exit(app, id);
    id
}

/// The media item that owns `file`, when one does.
async fn media_of(app: &TestApp, file: &Stored) -> Option<Uuid> {
    sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file.id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The stages of the `item_reference` rows from `source` to `target`.
async fn reference_stages(app: &TestApp, source: Uuid, target: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT stage_id FROM item_reference WHERE source_id = $1 AND target_id = $2 \
         ORDER BY stage_id",
    )
    .bind(source)
    .bind(target)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// After the save of `holder`, that embeds `file` in its text: the file has a
/// media item, and `holder` a reference to it on `stage`.
async fn assert_held(app: &TestApp, what: &str, holder: Uuid, file: &Stored, stage: Uuid) {
    let media = media_of(app, file).await.unwrap_or_else(|| {
        panic!(
            "{what}: the file {} that its text embeds has no media item: \
             the save did not read the name",
            file.uri()
        )
    });
    let stages = reference_stages(app, holder, media).await;
    assert!(
        stages.contains(&stage),
        "{what}: no item_reference row from {holder} to the media item {media} of {} on the \
         stage {stage}; rows on: {stages:?}",
        file.uri()
    );
}

/// A content item whose body names the file plainly.
#[test]
fn a_content_items_text_holds_a_file_named_with_a_space() {
    run_test(async {
        let app = plain_site();
        let owner = person(app).await;
        let file = stored(app, owner, NAME).await;
        let body = format!("<p>Look: {} and more</p>", file.plain());
        let item = page(app, owner, json!({ "field_body": body })).await;
        assert_held(app, "a content item", item, &file, LIVE_STAGE_ID).await;
    });
}

/// A translation whose text names the file percent-encoded in an `<img>`. The
/// row a translation writes is its own (kind 8): `references::holders` reads
/// it by its original's type, and its id is the source.
#[test]
fn a_translations_text_holds_a_file_named_with_a_space() {
    run_test(async {
        let app = plain_site();
        let owner = person(app).await;
        let file = stored(app, owner, NAME).await;
        let original = page(app, owner, json!({})).await;
        let words = json!({
            "field_body": format!("<p><img src=\"{}\" alt=\"x\"></p>", file.encoded())
        });
        app.state
            .items()
            .save_translation(original, "it", "Tradotto", &words, &admin())
            .await
            .expect("save the translation");
        let translation: Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE kind = 8 AND host_id = $1 AND language = 'it'",
        )
        .bind(original)
        .fetch_one(&app.db)
        .await
        .expect("the translation's row");
        assert_held(app, "a translation", translation, &file, LIVE_STAGE_ID).await;
    });
}

/// A comment whose body names the file plainly, posted through `ItemService`
/// as the comment form posts it.
#[test]
fn a_comments_text_holds_a_file_named_with_a_space() {
    run_test(async {
        use trovato_kernel::content::comment_kind::NewComment;
        let app = plain_site();
        let owner = person(app).await;
        let file = stored(app, owner, NAME).await;
        let host_type = format!("bg83h_host_{}", &suffix()[20..]);
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: host_type.clone(),
                label: host_type.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": [], "comment_mode": "open" })),
                kind: "content".to_string(),
            },
        )
        .await
        .expect("create the host type");
        let (db, owned) = (app.db.clone(), host_type.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(owned)
                .execute(&db)
                .await;
        });
        app.state.content_types().reload_from_db().await.unwrap();
        let host = create(app, &host_type, owner, true, LIVE_STAGE_ID, json!({})).await;
        forget_on_exit(app, host);
        let comment = app
            .state
            .items()
            .create_comment(
                NewComment {
                    host_id: host,
                    parent_id: None,
                    subject: None,
                    body: Some(format!("See {} here.", file.plain())),
                    body_format: None,
                },
                &admin(),
            )
            .await
            .expect("post the comment");
        assert_held(app, "a comment", comment.comment.id, &file, LIVE_STAGE_ID).await;
    });
}

/// A tag whose description names the file percent-encoded in an `<img>`,
/// created through `CategoryService` as the category admin creates it.
#[test]
fn a_tags_text_holds_a_file_named_with_a_space() {
    run_test(async {
        use trovato_kernel::models::CreateTag;
        let app = plain_site();
        let owner = person(app).await;
        let file = stored(app, owner, NAME).await;
        let category = format!("bg83h_{}", &suffix()[20..]);
        let (db, owned) = (app.db.clone(), category.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE category_id = $1",
                "DELETE FROM category WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(&owned).execute(&db).await;
            }
        });
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'Pictures', 0, 0)",
        )
        .bind(&category)
        .execute(&app.db)
        .await
        .expect("create the category");
        app.state.categories().invalidate_cache(&category);
        let tag = app
            .state
            .categories()
            .create_tag(CreateTag {
                category_id: category.clone(),
                label: "Holiday".to_string(),
                description: Some(format!("<p><img src=\"{}\" alt=\"x\"></p>", file.encoded())),
                slug: None,
                weight: None,
                parent_ids: None,
            })
            .await
            .expect("create the tag");
        assert_held(app, "a tag", tag.id, &file, LIVE_STAGE_ID).await;
    });
}

/// A text tile whose body names the file percent-encoded in an `<img>`,
/// created through `TileService` as the tile form creates it. The tile's id is
/// its placement's and its item's.
#[test]
fn a_tiles_text_holds_a_file_named_with_a_space() {
    run_test(async {
        use trovato_kernel::models::tile::CreateTile;
        let app = plain_site();
        let owner = person(app).await;
        let file = stored(app, owner, NAME).await;
        let tile = app
            .state
            .tiles()
            .create_named(CreateTile {
                machine_name: format!("bg83h_{}", &suffix()[20..]),
                label: "Picture".to_string(),
                region: None,
                tile_type: None,
                config: Some(json!({
                    "body": format!("<p><img src=\"{}\" alt=\"x\"></p>", file.encoded()),
                    "format": "filtered_html",
                })),
                visibility: None,
                weight: None,
                status: None,
                plugin: None,
                stage_id: None,
            })
            .await
            .expect("store the tile")
            .expect("the site has room for the tile");
        let db = app.db.clone();
        let id = tile.id;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tile_placement WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
            forget(&db, id).await;
        });
        assert_held(app, "a tile", tile.id, &file, LIVE_STAGE_ID).await;
    });
}

/// A stage revision of a Live page whose body names the file percent-encoded
/// in an `<img>`: the row is the stage's.
#[test]
fn a_stage_revisions_text_holds_a_file_named_with_a_space() {
    run_test(async {
        let app = plain_site();
        let owner = person(app).await;
        let file = stored(app, owner, NAME).await;
        let stage = common::create_test_stage(app, "bg83h").await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item_reference WHERE stage_id = $1",
                "DELETE FROM stage_item_revision WHERE stage_id = $1",
                "DELETE FROM stage_deletion WHERE stage_id = $1",
                "DELETE FROM url_alias WHERE stage_id = $1",
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM stage_publish WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&db).await;
            }
        });
        let item = page(app, owner, json!({})).await;
        let body = format!("<p><img src=\"{}\" alt=\"x\"></p>", file.encoded());
        app.state
            .items()
            .update_in_stage(
                item,
                UpdateItem {
                    fields: Some(json!({ "field_body": body })),
                    ..no_change()
                },
                stage,
                &admin(),
            )
            .await
            .expect("save in the stage")
            .expect("the item");
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2",
        )
        .bind(stage)
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(pending, 1, "the save is an open stage revision");
        assert_held(app, "a stage revision", item, &file, stage).await;
    });
}

/// Erasing a person takes the addresses of their files, named with spaces
/// and letters outside ASCII, out of another person's published text: the
/// address alone goes (`marker` and path, as `remove_erased_references`
/// removes it), the words and markup around it stay byte for byte, as does the
/// address of that person's own file, and no reference of the text is left to
/// the erased files' media items.
#[test]
fn erasing_a_person_takes_their_oddly_named_files_out_of_anothers_text() {
    run_test(async {
        let app = plain_site();
        let erased = person(app).await;
        let other = person(app).await;
        let cafe = stored(app, erased, CAFE).await;
        let photo = stored(app, erased, PHOTO).await;
        let kept = stored(app, other, KEEP).await;
        let text = |cafe: &str, photo: &str| {
            format!(
                "<p>前 {cafe} 後</p><p>写真は<img src=\"{photo}\" alt=\"写真\">です</p>\
                 <p><img src=\"{}\" alt=\"残る\"></p>",
                kept.encoded()
            )
        };
        let item = page(
            app,
            other,
            json!({ "field_body": text(&cafe.plain(), &photo.encoded()) }),
        )
        .await;
        let erased_media = [media_of(app, &cafe).await, media_of(app, &photo).await];

        assert!(
            app.state
                .users()
                .delete(
                    erased,
                    &UserContext::authenticated(erased, vec![]),
                    app.state.session_registry(),
                )
                .await
                .expect("erase the person")
        );

        let body: String =
            sqlx::query_scalar("SELECT fields ->> 'field_body' FROM item WHERE id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .expect("the other person's item stays");
        for (file, address) in [(&cafe, cafe.plain()), (&photo, photo.encoded())] {
            assert!(
                !body.contains(&address) && !body.contains(&file.path),
                "the erased file {} is still in the text: {body}",
                file.uri()
            );
        }
        assert_eq!(
            body,
            text("", ""),
            "only the erased files' addresses are taken out"
        );
        assert!(body.contains(&kept.encoded()), "the other file stays");
        for (name, media) in [(CAFE, erased_media[0]), (PHOTO, erased_media[1])] {
            let media = media.unwrap_or_else(|| {
                panic!("{name}: the save gave the erased file no media item to begin with")
            });
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM item_reference WHERE source_id = $1 AND target_id = $2",
            )
            .bind(item)
            .bind(media)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(left, 0, "{name}: the text still references its media item");
        }
    });
}
