// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A file with any valid name, shown by an item, belongs to a media item, is
//! referenced by the item that shows it, has a correct address wherever the
//! kernel prints one, and is served to exactly the visitors who may see that
//! item (BG83a).
//!
//! - [`every_name_is_owned_referenced_printed_and_served`]: one table of names,
//!   each written plain, percent encoded and in an HTML attribute with
//!   entities, where that form can express it, each run through the same steps.
//! - [`the_longest_stored_name_wins`]: with `a` and `a (1).jpg` both stored, a
//!   text names exactly the one it spells, in the index, at the route and in an
//!   erasure.
//! - [`accents_typed_two_ways_name_one_file`]: a composed text names a file
//!   stored decomposed, and the other way round, when it is the only one.
//! - [`refusals_name_nothing_and_answer_404`]: `..` however written, NUL, `\`,
//!   a leading `/` and invalid UTF-8 name nothing; a file only a draft shows,
//!   and another site's file, stay shut.
//! - [`rebuild_repairs_what_the_old_scan_skipped`]: rows written the old way are
//!   repaired by `trovato references rebuild`, which is safe to run twice and
//!   beside live saves.
//!
//! On the sites of `media_serving_test` (`media_serving_site`), a scratch
//! database of this target's own. Every row and byte a test makes is removed
//! when it ends.
//!
//! Requires Postgres and Redis.

mod common;
mod media_serving_site;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use media_serving_site::{PAGE, account, create, plain_site};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Every name the table runs, with what it is.
const NAMES: &[(&str, &str)] = &[
    ("a photo from a phone", "IMG_2459 (1).jpg"),
    ("brackets", "a [2].jpg"),
    ("a comma and a semicolon", "a,b;c.jpg"),
    ("an ampersand", "a&b.jpg"),
    ("quotes", "it's \"x\".jpg"),
    ("a percent sign", "100%.jpg"),
    ("a percent sequence", "a%20b.jpg"),
    ("a hash", "a#1.jpg"),
    ("a question mark", "a?b.jpg"),
    ("a plus", "a+b.jpg"),
    ("two dots inside a segment", "a..b.jpg"),
    ("an accent, composed", "caff\u{e8}.jpg"),
    ("an accent, decomposed", "caffe\u{300}.jpg"),
    ("another script", "写真.jpg"),
    ("an emoji", "\u{1F41F}.jpg"),
    ("a leading space", " lead.jpg"),
    ("a trailing space", "trail.jpg "),
    ("an ordinary name", "IMG_2459-1.jpg"),
];

/// A stored file: its row, its bytes and its key.
struct Stored {
    id: Uuid,
    /// The storage key, decoded: what follows `local://`.
    key: String,
    bytes: Vec<u8>,
}

impl Stored {
    /// Its address as a browser is to ask for it: every byte of each segment
    /// but the unreserved ones percent encoded.
    fn printed(&self) -> String {
        format!("/files/{}", encoded(&self.key))
    }
}

/// `key` percent encoded segment by segment, every byte but `A-Z a-z 0-9 - . _ ~`.
fn encoded(key: &str) -> String {
    key.split('/')
        .map(|segment| {
            let mut out = String::new();
            for byte in segment.bytes() {
                if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                    out.push(char::from(byte));
                } else {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// `text` as it is written inside a double quoted HTML attribute.
fn in_attribute(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Whether a `/files/` address written plain reads back as `key`: no `?` or
/// `#`, which end a path, and no percent sequence, which a reader decodes.
fn plain_expresses(key: &str) -> bool {
    let bytes = key.as_bytes();
    !key.contains(['?', '#'])
        && !bytes
            .windows(3)
            .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
}

/// Store `name` under a directory of its own on `site`, owned by `owner`,
/// with bytes of its own: removed, with the media item a save gives it, when
/// the test ends.
async fn stored_on(app: &TestApp, site: Uuid, owner: Uuid, dir: &str, name: &str) -> Stored {
    let id = Uuid::now_v7();
    let key = format!("{dir}/{name}");
    let bytes = format!("bg83a bytes of {id}").into_bytes();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed, tenant_id) \
         VALUES ($1, $2, $3, $4, 'image/jpeg', $5, 1, 1, 1, $6)",
    )
    .bind(id)
    .bind(owner)
    .bind(name.trim())
    .bind(format!("local://{key}"))
    .bind(i64::try_from(bytes.len()).unwrap())
    .bind(site)
    .execute(&app.db)
    .await
    .unwrap_or_else(|e| panic!("store {key:?}: {e}"));
    let (db, files, uri) = (
        app.db.clone(),
        app.state.files().clone(),
        format!("local://{key}"),
    );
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
        let _ = files.storage().delete(&uri).await;
    });
    app.state
        .files()
        .storage()
        .write(&format!("local://{key}"), &bytes)
        .await
        .expect("store the file's bytes");
    Stored { id, key, bytes }
}

async fn stored(app: &TestApp, dir: &str, name: &str) -> Stored {
    stored_on(app, DEFAULT_TENANT_ID, Uuid::nil(), dir, name).await
}

/// A directory no other test writes to.
fn dir() -> String {
    format!("bg83a/{}", Uuid::now_v7().simple())
}

/// Delete item `id` and its reference rows.
async fn forget(db: &sqlx::PgPool, id: Uuid) {
    let _ = sqlx::query("DELETE FROM item_reference WHERE source_id = $1 OR target_id = $1")
        .bind(id)
        .execute(db)
        .await;
    let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .execute(db)
        .await;
    let _ = sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(db)
        .await;
}

fn forget_on_exit(app: &TestApp, id: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move { forget(&db, id).await });
}

/// A Live page whose body is `body`, saved through `ItemService` as its form
/// saves it, published or not: removed when the test ends.
async fn page(app: &TestApp, published: bool, body: &str) -> Uuid {
    let id = create(
        app,
        PAGE,
        Uuid::nil(),
        published,
        LIVE_STAGE_ID,
        json!({ "field_body": { "value": body, "format": "full_html" } }),
    )
    .await;
    forget_on_exit(app, id);
    id
}

/// A published Live page written the way a save before this change left it
/// (`Item::create`, which gives no file a media item and writes no reference).
async fn page_written_the_old_way(app: &TestApp, body: &str) -> Uuid {
    let id = Item::create(
        &app.db,
        CreateItem {
            item_type: PAGE.to_string(),
            title: format!("bg83a {}", Uuid::now_v7().simple()),
            author_id: Uuid::nil(),
            status: Some(1),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(json!({ "field_body": { "value": body, "format": "full_html" } })),
            stage_id: Some(LIVE_STAGE_ID),
            language: None,
            log: None,
        },
    )
    .await
    .expect("create a page the old way")
    .id;
    forget_on_exit(app, id);
    id
}

async fn media_of(app: &TestApp, file: &Stored) -> Option<Uuid> {
    sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file.id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The media items `source` references, sorted.
async fn referenced(app: &TestApp, source: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT DISTINCT target_id FROM item_reference WHERE source_id = $1 ORDER BY target_id",
    )
    .bind(source)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// What an anonymous visitor gets at the raw request path `path`.
async fn visit(app: &TestApp, path: &str) -> (StatusCode, Vec<u8>) {
    let response = app
        .request(Request::get(path).body(Body::empty()).unwrap())
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, bytes.to_vec())
}

/// The address the kernel prints for `file` (`GET /file/{id}`), as a visitor.
async fn printed_address(app: &TestApp, file: &Stored) -> Option<String> {
    let (status, body) = visit(app, &format!("/file/{}", file.id)).await;
    if status != StatusCode::OK {
        return None;
    }
    let info: Value = serde_json::from_slice(&body).ok()?;
    info["url"].as_str().map(str::to_string)
}

/// Each form a text can name `key` in, where it can: `(form, text)`.
fn forms(key: &str) -> Vec<(&'static str, String)> {
    let mut forms = vec![
        (
            "percent encoded in an attribute",
            format!("<p><img src=\"/files/{}\" alt=\"x\"></p>", encoded(key)),
        ),
        (
            "a plain storage key",
            format!("<p>see local://{key} here</p>"),
        ),
    ];
    if plain_expresses(key) {
        forms.push(("plain in prose", format!("<p>see /files/{key} here</p>")));
        forms.push((
            "in an attribute with entities",
            format!(
                "<p><img src=\"/files/{}\" alt=\"x\"></p>",
                in_attribute(key)
            ),
        ));
    }
    forms
}

/// Every name, in every form: stored, shown by a published page, given one
/// media item, referenced by the page, printed at its encoded address, and
/// fetched there by a visitor with its own bytes.
#[test]
fn every_name_is_owned_referenced_printed_and_served() {
    run_test(async {
        let app = plain_site();
        let mut failures = Vec::new();
        for (what, name) in NAMES {
            for (form, _) in forms(name) {
                let file = stored(app, &dir(), name).await;
                let text = forms(&file.key)
                    .into_iter()
                    .find(|(f, _)| *f == form)
                    .unwrap()
                    .1;
                let case = format!("{what} {name:?}, {form}");
                let shown_by = page(app, true, &text).await;
                let Some(media) = media_of(app, &file).await else {
                    failures.push(format!("{case}: no media item owns the file"));
                    continue;
                };
                let owners: i64 =
                    sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE media_id = $1")
                        .bind(media)
                        .fetch_one(&app.db)
                        .await
                        .unwrap();
                if owners != 1 {
                    failures.push(format!("{case}: its media item owns {owners} files"));
                }
                if referenced(app, shown_by).await != vec![media] {
                    failures.push(format!(
                        "{case}: the page does not reference its media item"
                    ));
                }
                match printed_address(app, &file).await {
                    Some(address) if address == file.printed() => {}
                    other => failures.push(format!(
                        "{case}: printed at {other:?}, not {:?}",
                        file.printed()
                    )),
                }
                let (status, bytes) = visit(app, &file.printed()).await;
                if status != StatusCode::OK || bytes != file.bytes {
                    failures.push(format!(
                        "{case}: a visitor at {} gets {status}",
                        file.printed()
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// With `a` and `a (1).jpg` stored side by side, each text names exactly the
/// one it spells: in the reference index, at the route and when the owner of
/// one is erased.
#[test]
fn the_longest_stored_name_wins() {
    run_test(async {
        let app = plain_site();
        let (erased, kept) = (person(app).await, person(app).await);
        let dir = dir();
        let short = stored_on(app, DEFAULT_TENANT_ID, erased, &dir, "a").await;
        let long = stored_on(app, DEFAULT_TENANT_ID, kept, &dir, "a (1).jpg").await;
        let names_long = page(
            app,
            true,
            &format!("<p>see /files/{dir}/a (1).jpg here</p>"),
        )
        .await;
        let names_short = page(app, true, &format!("<p>see /files/{dir}/a, and more</p>")).await;
        let encoded_long = page(
            app,
            true,
            &format!("<p><img src=\"/files/{dir}/a%20(1).jpg\"></p>"),
        )
        .await;
        let both = format!(
            "<p>前 /files/{dir}/a (1).jpg 中 /files/{dir}/a 後</p><p>\u{1F41F} local://{dir}/a</p>"
        );
        let names_both = page(app, true, &both).await;
        let (short_media, long_media) = (
            media_of(app, &short).await.expect("a has a media item"),
            media_of(app, &long)
                .await
                .expect("a (1).jpg has a media item"),
        );
        assert_eq!(referenced(app, names_long).await, vec![long_media]);
        assert_eq!(referenced(app, names_short).await, vec![short_media]);
        assert_eq!(referenced(app, encoded_long).await, vec![long_media]);
        let mut expected = vec![short_media, long_media];
        expected.sort();
        assert_eq!(referenced(app, names_both).await, expected);

        assert_eq!(visit(app, &format!("/files/{dir}/a")).await.1, short.bytes);
        assert_eq!(
            visit(app, &format!("/files/{dir}/a%20(1).jpg")).await.1,
            long.bytes
        );

        // Erasing the owner of `a` takes out its addresses alone.
        app.state
            .users()
            .delete(
                erased,
                &UserContext::authenticated(erased, vec![]),
                app.state.session_registry(),
            )
            .await
            .expect("erase the person");
        let body: String =
            sqlx::query_scalar("SELECT fields -> 'field_body' ->> 'value' FROM item WHERE id = $1")
                .bind(names_both)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            body,
            format!("<p>前 /files/{dir}/a (1).jpg 中  後</p><p>\u{1F41F} </p>")
        );
        assert_eq!(referenced(app, names_both).await, vec![long_media]);
    });
}

/// An account of the test's own, removed when it ends.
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

/// A text that types an accent one way names the file stored the other way
/// when it is the only one of the site that fits, at the route as in the
/// index; where both are stored, each text names its own.
#[test]
fn accents_typed_two_ways_name_one_file() {
    run_test(async {
        let app = plain_site();
        let (composed, decomposed) = ("caff\u{e8}.jpg", "caffe\u{300}.jpg");
        for (stored_as, typed_as) in [(decomposed, composed), (composed, decomposed)] {
            let dir = dir();
            let file = stored(app, &dir, stored_as).await;
            let shown_by = page(
                app,
                true,
                &format!("<p><img src=\"/files/{dir}/{}\"></p>", encoded(typed_as)),
            )
            .await;
            let media = media_of(app, &file)
                .await
                .unwrap_or_else(|| panic!("{stored_as:?} typed {typed_as:?}: no media item"));
            assert_eq!(referenced(app, shown_by).await, vec![media]);
            let (status, bytes) = visit(app, &format!("/files/{dir}/{}", encoded(typed_as))).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{stored_as:?} asked as {typed_as:?}"
            );
            assert_eq!(bytes, file.bytes);
        }

        let dir = dir();
        let one = stored(app, &dir, composed).await;
        let other = stored(app, &dir, decomposed).await;
        for (file, typed_as) in [(&one, composed), (&other, decomposed)] {
            let shown_by = page(
                app,
                true,
                &format!("<p><img src=\"/files/{dir}/{}\"></p>", encoded(typed_as)),
            )
            .await;
            let media = media_of(app, file).await.expect("a media item");
            assert_eq!(referenced(app, shown_by).await, vec![media]);
            let (_, bytes) = visit(app, &format!("/files/{dir}/{}", encoded(typed_as))).await;
            assert_eq!(bytes, file.bytes, "{typed_as:?}");
        }
    });
}

/// `..` as a segment however it is written, NUL, `\`, a leading `/` and
/// invalid UTF-8 name nothing and answer 404; a file only a draft shows stays
/// 404 to a visitor; a text never names another site's file.
#[test]
fn refusals_name_nothing_and_answer_404() {
    run_test(async {
        let app = plain_site();
        let dir = dir();
        let target = stored(app, &dir, "x y.jpg").await;
        let decoy = stored(app, &format!("{dir}/sub"), "z.jpg").await;
        // The target is public: a published page shows it.
        page(app, true, &format!("<p>see /files/{dir}/x y.jpg here</p>")).await;
        assert_eq!(
            visit(app, &format!("/files/{dir}/x%20y.jpg")).await,
            (StatusCode::OK, target.bytes.clone())
        );

        let sneaky = [
            format!("/files/{dir}/sub/../x%20y.jpg"),
            format!("/files/{dir}/sub/%2e%2e/x%20y.jpg"),
            format!("/files/{dir}/sub/%2E%2E/x%20y.jpg"),
            format!("/files/{dir}/sub/%252e%252e/x%20y.jpg"),
            format!("/files/{dir}/sub/..%2fx%20y.jpg"),
            format!("/files/{dir}%5cx%20y.jpg"),
            format!("/files/{dir}/x%20y.jpg%00"),
            format!("/files//{dir}/x%20y.jpg"),
            format!("/files/%2f{dir}/x%20y.jpg"),
            format!("/files/{dir}/x%20y%FF.jpg"),
        ];
        for path in &sneaky {
            assert_eq!(visit(app, path).await.0, StatusCode::NOT_FOUND, "{path}");
        }

        // None of them, in a text, names a file.
        let other = stored(app, &dir, "w.jpg").await;
        let texts = [
            format!("<p>/files/{dir}/sub/../w.jpg</p>"),
            format!("<p><img src=\"/files/{dir}/sub/%2e%2e/w.jpg\"></p>"),
            format!("<p><img src=\"/files/{dir}/sub/%252e%252e/w.jpg\"></p>"),
            format!("<p>local://{dir}/sub/../w.jpg</p>"),
            format!("<p>local://{dir}/sub/%2e%2e/w.jpg</p>"),
            format!("<p><img src=\"/files//{dir}/w.jpg\"></p>"),
            format!("<p><img src=\"/files/{dir}%5cw.jpg\"></p>"),
            format!("<p><img src=\"/files/{dir}/w.jpg%00\"></p>"),
            format!("<p><img src=\"/files/{dir}/w%FF.jpg\"></p>"),
        ];
        for text in &texts {
            let by = page(app, true, text).await;
            assert_eq!(referenced(app, by).await, Vec::<Uuid>::new(), "{text}");
        }
        assert_eq!(media_of(app, &other).await, None, "w.jpg was named");
        assert_eq!(media_of(app, &decoy).await, None, "z.jpg was named");

        // Only a draft shows it: shut to a visitor, whatever its name.
        let draft_only = stored(app, &dir, "IMG_2459 (1).jpg").await;
        page(
            app,
            false,
            &format!("<p><img src=\"/files/{dir}/IMG_2459%20(1).jpg\"></p>"),
        )
        .await;
        assert!(
            media_of(app, &draft_only).await.is_some(),
            "the draft's file has a media item"
        );
        assert_eq!(
            visit(app, &draft_only.printed()).await.0,
            StatusCode::NOT_FOUND
        );

        // Another site's file, at the very key a text spells, is never named.
        let site = other_site(app).await;
        let theirs = stored_on(app, site, Uuid::nil(), &dir, "their photo.jpg").await;
        let by = page(
            app,
            true,
            &format!("<p>see /files/{dir}/their photo.jpg here</p>"),
        )
        .await;
        assert_eq!(referenced(app, by).await, Vec::<Uuid>::new());
        assert_eq!(media_of(app, &theirs).await, None);
    });
}

/// A site of the test's own, removed when it ends.
async fn other_site(app: &TestApp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenant (id, name, machine_name, status, created, data) \
         VALUES ($1, 'BG83a other', $2, TRUE, 1, '{}'::jsonb)",
    )
    .bind(id)
    .bind(format!("bg83a_{}", &id.simple().to_string()[20..]))
    .execute(&app.db)
    .await
    .expect("make another site");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// What the index and the files hold for the pages and files of a repair.
async fn state_of(app: &TestApp, pages: &[Uuid], files: &[&Stored]) -> Value {
    let ids: Vec<Uuid> = files.iter().map(|f| f.id).collect();
    sqlx::query_scalar(
        "SELECT jsonb_build_object( \
           'refs', (SELECT COALESCE(jsonb_agg(jsonb_build_array(source_id, target_id, field, \
                           stage_id, public_use) ORDER BY source_id, target_id, field), '[]') \
                    FROM item_reference WHERE source_id = ANY($1)), \
           'owners', (SELECT jsonb_agg(jsonb_build_array(id, media_id) ORDER BY id) \
                      FROM file_managed WHERE id = ANY($2)), \
           'media', (SELECT COUNT(*) FROM item i WHERE i.id IN \
                      (SELECT media_id FROM file_managed WHERE id = ANY($2))))",
    )
    .bind(pages)
    .bind(&ids)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// A page and its photo written the old way (the file has no media item, the
/// page no reference): the photo is 404 to a visitor until `trovato references
/// rebuild` runs, and 200 after; a second run changes nothing; a run beside
/// live saves neither deadlocks nor loses a reference.
#[test]
fn rebuild_repairs_what_the_old_scan_skipped() {
    run_test(async {
        let app = plain_site();
        let dir = dir();
        let photo = stored(app, &dir, "IMG_2459 (1).jpg").await;
        let front = page_written_the_old_way(
            app,
            &format!("<p><img src=\"/files/{dir}/IMG_2459%20(1).jpg\" alt=\"The front page\"></p>"),
        )
        .await;
        assert_eq!(media_of(app, &photo).await, None);
        assert_eq!(visit(app, &photo.printed()).await.0, StatusCode::NOT_FOUND);

        trovato_kernel::content::references::rebuild_sites(&app.db, None)
            .await
            .expect("rebuild");
        let media = media_of(app, &photo)
            .await
            .expect("the rebuild gave it a media item");
        assert_eq!(referenced(app, front).await, vec![media]);
        let (status, bytes) = visit(app, &photo.printed()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, photo.bytes);

        let once = state_of(app, &[front], &[&photo]).await;
        trovato_kernel::content::references::rebuild_sites(&app.db, None)
            .await
            .expect("rebuild again");
        assert_eq!(
            state_of(app, &[front], &[&photo]).await,
            once,
            "a second run changed something"
        );

        // Beside live saves: pages written the old way, each saved again and
        // again while a rebuild runs, some saves adding a file and some taking
        // one away.
        let mut files = Vec::new();
        let mut pages = Vec::new();
        for n in 0..6 {
            let file = stored(app, &dir, &format!("beside {n} (copy).jpg")).await;
            pages.push(
                page_written_the_old_way(
                    app,
                    &format!("<p>see /files/{dir}/beside {n} (copy).jpg here</p>"),
                )
                .await,
            );
            files.push(file);
        }
        let saves = {
            let (pages, dir) = (pages.clone(), dir.clone());
            async move {
                for round in 0..4 {
                    for (n, id) in pages.iter().enumerate() {
                        let body = if (round + n) % 2 == 0 {
                            format!("<p>see /files/{dir}/beside {n} (copy).jpg here</p>")
                        } else {
                            format!(
                                "<p>see /files/{dir}/beside {n} (copy).jpg and /files/{dir}/beside {} (copy).jpg</p>",
                                (n + 1) % 6
                            )
                        };
                        save(app, *id, &body).await;
                    }
                }
            }
        };
        let rebuild = async {
            for _ in 0..3 {
                trovato_kernel::content::references::rebuild_sites(&app.db, None)
                    .await
                    .expect("a rebuild beside saves");
            }
        };
        tokio::join!(saves, rebuild);
        let files: Vec<&Stored> = files.iter().collect();
        let after = state_of(app, &pages, &files).await;
        trovato_kernel::content::references::rebuild_sites(&app.db, None)
            .await
            .expect("rebuild once the saves are done");
        assert_eq!(
            state_of(app, &pages, &files).await,
            after,
            "the saves beside the rebuild left a reference out, or one too many"
        );
        for (n, id) in pages.iter().enumerate() {
            let media = media_of(app, files[n])
                .await
                .expect("every file has a media item");
            assert!(referenced(app, *id).await.contains(&media), "page {n}");
        }
    });
}

/// Save `item` with `body` through `ItemService`, as its form does.
async fn save(app: &TestApp, item: Uuid, body: &str) {
    app.state
        .items()
        .update(
            item,
            UpdateItem {
                title: None,
                status: None,
                promote: None,
                sticky: None,
                fields: Some(json!({ "field_body": { "value": body, "format": "full_html" } })),
                log: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &media_serving_site::admin(),
        )
        .await
        .unwrap_or_else(|e| panic!("save {item}: {e:#}"));
}

/// A small, seeded generator: the same cases on every run.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next()).unwrap() % n
    }
}

/// The SQL that narrows the files an item may name by address
/// (`file::address::may_name_sql`, what `references::names_file` runs) is never
/// false where the reader finds the name, over random names written in random
/// texts: plain, percent encoded in part or whole, with entities, beside
/// random words.
#[test]
fn the_sql_narrowing_never_misses_a_name_the_reader_finds() {
    use trovato_kernel::file::address;
    run_test(async {
        let app = plain_site();
        let alphabet: Vec<char> = "aZ7 ()[],;&'\"%#?+.-_~é\u{301}写🐟<>=/:x9"
            .chars()
            .collect();
        let words = [
            "see",
            "<p>",
            "</p>",
            "<img src=\"",
            "\">",
            " ",
            "\n",
            "'",
            "前",
            "%",
            "&#39;",
            "&amp;",
        ];
        let mut random = Seeded(0x0B83A);
        let (mut texts, mut uris, mut found) = (Vec::new(), Vec::new(), Vec::new());
        while texts.len() < 600 {
            let length = 1 + random.below(14);
            let name: String = (0..length)
                .map(|_| alphabet[random.below(alphabet.len())])
                .collect();
            let name = format!("d{}/{}", random.below(9), name.trim_start_matches('/'));
            if !address::is_valid_key(&name) {
                continue;
            }
            let written = match random.below(4) {
                0 => name.clone(),
                1 => address::encode(&name),
                2 => name
                    .replace('&', "&amp;")
                    .replace('\'', "&#39;")
                    .replace('"', "&quot;"),
                _ => name
                    .chars()
                    .map(|c| {
                        if random.below(3) == 0 {
                            let mut buf = [0u8; 4];
                            c.encode_utf8(&mut buf)
                                .bytes()
                                .map(|b| format!("%{b:02x}"))
                                .collect()
                        } else {
                            c.to_string()
                        }
                    })
                    .collect(),
            };
            let marker = if random.below(2) == 0 {
                "/files/"
            } else {
                "local://"
            };
            let text = format!(
                "{}{}{marker}{written}{}{}",
                words[random.below(words.len())],
                words[random.below(words.len())],
                words[random.below(words.len())],
                words[random.below(words.len())],
            );
            found.push(address::Named::in_text(&text).may_be(&name));
            texts.push(json!({ "field_body": { "value": text } }));
            uris.push(address::uri_of(&name));
        }
        assert!(
            found.iter().filter(|f| **f).count() > 300,
            "the generator writes names the reader finds"
        );
        let missed: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT t.n FROM unnest($1::jsonb[], $2::text[], $3::bool[]) WITH ORDINALITY \
                 AS t(fields, uri, found, n) \
             CROSS JOIN LATERAL (SELECT t.uri AS uri) f \
             WHERE t.found AND NOT {}",
            address::may_name_sql("t.fields", "f")
        )))
        .bind(&texts)
        .bind(&uris)
        .bind(&found)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let missed: Vec<String> = missed
            .iter()
            .map(|n| {
                format!(
                    "{} in {}",
                    uris[usize::try_from(*n - 1).unwrap()],
                    texts[usize::try_from(*n - 1).unwrap()]
                )
            })
            .collect();
        assert!(
            missed.is_empty(),
            "the narrowing missed:\n{}",
            missed.join("\n")
        );
    });
}

/// The cost of a save and of a rebuild of one item whose body is 1 MB with
/// 5,000 file addresses, printed for a body of ordinary names only and for
/// one where half the names have a space: a timing, not a check, so it
/// asserts no time and runs by hand
/// (`cargo test --test file_names_test the_cost -- --ignored --nocapture`).
#[test]
#[ignore = "a timing, not a check: run by hand on a quiet machine"]
fn the_cost_of_a_megabyte_with_five_thousand_addresses() {
    run_test(async {
        let app = plain_site();
        for (what, spaced) in [("ordinary names", false), ("half with a space", true)] {
            let dir = dir();
            let mut files = Vec::new();
            for n in 0..50 {
                files.push(stored(app, &dir, &format!("photo-{n}.jpg")).await);
                let other = if spaced {
                    format!("photo ({n}).jpg")
                } else {
                    format!("photo_{n}.jpg")
                };
                files.push(stored(app, &dir, &other).await);
            }
            let mut body = String::with_capacity(1 << 20);
            for n in 0..5_000 {
                let file = &files[n % files.len()];
                body.push_str(&format!(
                    "<p>Paragraph {n} of the long read, with words around the picture so the \
                     text is as long as a real one. <img src=\"/files/{}\" alt=\"picture {n}\"> \
                     And more words after it, to the end of the paragraph.</p>\n",
                    file.key
                ));
            }
            while body.len() < (1 << 20) {
                body.push_str("<p>Filler words of the long read.</p>\n");
            }
            let started = std::time::Instant::now();
            let item = page(app, true, &body).await;
            let created = started.elapsed();
            let started = std::time::Instant::now();
            save(app, item, &format!("{body}<p>edited</p>")).await;
            let saved = started.elapsed();
            let started = std::time::Instant::now();
            trovato_kernel::content::references::rebuild_sites(&app.db, None)
                .await
                .expect("rebuild");
            let rebuilt = started.elapsed();
            let owned: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM file_managed WHERE id = ANY($1) AND media_id IS NOT NULL",
            )
            .bind(files.iter().map(|f| f.id).collect::<Vec<_>>())
            .fetch_one(&app.db)
            .await
            .unwrap();
            eprintln!(
                "{what}: body {} bytes, 5000 addresses, 100 files, {owned} owned after: \
                 create {created:?}, save {saved:?}, rebuild of the site {rebuilt:?}",
                body.len()
            );
        }
    });
}
