#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every stored translation becomes an item (BG167): the migration, what stops
//! it, and what a reader and a writer of the old name find after it.
//!
//! Each test has a database of its own, brought to just before the move and
//! given translations in the old table.

mod common;
mod upgrade_notes;

use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::content::translation;
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::stage::undo::UndoEntry;
use trovato_sdk::types::{FieldDefinition, FieldType};
use trovato_test_utils::{ScratchDb, ScratchRun};
use uuid::Uuid;

/// The first of the three files of the move.
const MOVE: &str = "incompatible_translations_into_items";

/// A database just before the translations move, with the table as the plugin
/// of that release made it: a copy of one that the first test to ask migrates.
async fn before_the_move(label: &str) -> ScratchDb {
    static TEMPLATE: tokio::sync::OnceCell<(ScratchRun, String)> =
        tokio::sync::OnceCell::const_new();
    let (run, template) = TEMPLATE
        .get_or_init(|| async {
            let run = ScratchRun::begin_scratch_run().await;
            let db = ScratchDb::create(&run.scratch_label("bg167_template")).await;
            migrate_to_before(db.pool(), MOVE).await;
            (run, db.keep_until_exit().await)
        })
        .await;
    ScratchDb::create_from_template(&run.scratch_label(label), template).await
}

/// Migrate `pool` to just before the migration `stop`, with the translations'
/// table as the plugin made it.
async fn migrate_to_before(pool: &PgPool, stop: &str) {
    migrate_kernel_to_before(pool, stop).await;
    let plugin = common::project_root().join("plugins/trovato_content_translation/migrations");
    let mut files: Vec<_> = std::fs::read_dir(plugin)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    for file in files {
        sqlx::raw_sql(sqlx::AssertSqlSafe(std::fs::read_to_string(&file).unwrap()))
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    }
}

/// The kernel's own migrations of [`migrate_to_before`].
async fn migrate_kernel_to_before(pool: &PgPool, stop: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == stop)
        .map(|m| m.version)
        .expect(stop);
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator.run(pool).await.expect("migrate to before it");
}

/// The `n`th item of the seed.
fn item(n: u32) -> Uuid {
    Uuid::from_u128((1 << 120) | u128::from(n))
}

/// The two files of the seed.
const FILES: [&str; 2] = [
    "02000000-0000-0000-0000-000000000001",
    "02000000-0000-0000-0000-000000000002",
];

/// A photo that differs from the original's is in one translation, so the
/// field is translatable afterwards; no `note` differs.
fn house_fields() -> Value {
    json!([
        {"field_name": "body", "label": "Body", "field_type": "TextLong"},
        {"field_name": "tagline", "label": "Tagline", "field_type": {"Text": {"max_length": null}}},
        {"field_name": "price", "label": "Price", "field_type": "Integer"},
        {"field_name": "photo", "label": "Photo", "field_type": "File"},
        {"field_name": "booking", "label": "Booking", "field_type": "Link"},
        {"field_name": "map", "label": "Map", "field_type": "Link"},
        {"field_name": "friend", "label": "Friend", "field_type": {"RecordReference": "house"}}
    ])
}

fn original_fields() -> Value {
    json!({
        "body": {"value": "A house of stone.", "format": "plain_text"},
        "price": 3,
        "photo": FILES[0],
        "booking": {"uri": "/book", "title": "Book", "new_tab": true},
        "map": {"uri": "/map", "title": "Map"},
        "friend": null
    })
}

/// The translations of the seed: item, language, title, fields, machine draft.
fn rows() -> Vec<(Uuid, &'static str, &'static str, Value, bool)> {
    let copies = json!({
        "body": {"value": "Una casa di pietra.", "format": "plain_text"},
        "price": 3, "photo": FILES[0], "friend": null,
        "booking": {"uri": "/book", "title": "Prenota", "new_tab": true},
        "map": {"uri": "/map", "title": "Map"},
        "gone": "words of a field the type lost"
    });
    vec![
        // Copies of shared values, a link with its own title and one without.
        (item(1), "it", "Casa 1", copies, true),
        // A photo of its own; a link without a title, which prints none.
        (
            item(1),
            "fr",
            "Maison 1",
            json!({"photo": FILES[1], "booking": {"uri": "/book", "new_tab": true}}),
            false,
        ),
        // An address of its own, a link that opens differently, a null value.
        (
            item(2),
            "it",
            "Casa 2",
            json!({"map": {"uri": "/mappa", "title": "Mappa"},
                   "booking": {"uri": "/book", "title": "Prenota"}, "tagline": null}),
            false,
        ),
        // No fields, null for them, and a value nothing ever showed.
        (item(3), "it", "Casa 3", json!({}), false),
        (item(3), "fr", "Maison 3", Value::Null, false),
        (item(4), "it", "Casa 4", json!("only a word"), false),
        // Without a title: the page shows the original's. On an unpublished item.
        (item(5), "it", "", json!({"tagline": "Tranquilla"}), false),
        // On an item that is new on a stage, and on another site's.
        (item(6), "it", "Casa 6", json!({"price": 3}), false),
        (
            item(7),
            "it",
            "Casa 7",
            json!({"tagline": "Altrove"}),
            false,
        ),
    ]
}

struct Seed {
    stage: Uuid,
    site: Uuid,
}

async fn seed(pool: &PgPool) -> Seed {
    // As the release of that schema writes one: this release's own table is not there yet.
    let stage = Uuid::now_v7();
    sqlx::query(
        "WITH tag AS (INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
             VALUES ($1, 'stages', 'Spring', 0, 1, 1) RETURNING id) \
         INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
             VALUES ($1, 'spring', 'internal', false)",
    )
    .bind(stage)
    .execute(pool)
    .await
    .unwrap();
    let seeded = Seed {
        stage,
        site: Uuid::now_v7(),
    };
    for (id, label) in [("it", "Italian"), ("fr", "French")] {
        sqlx::query("INSERT INTO language (id, label) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(label)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings) \
         VALUES ('house', 'House', 'core', jsonb_build_object('fields', $1::jsonb))",
    )
    .bind(house_fields())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'Other', 'other')")
        .bind(seeded.site)
        .execute(pool)
        .await
        .unwrap();
    let live = LIVE_STAGE_ID;
    let home: Uuid = "0193a5a0-0001-7000-8000-000000000001".parse().unwrap();
    for n in 1..=7_u32 {
        let site = if n == 7 { seeded.site } else { home };
        let author: Uuid = sqlx::query_scalar(
            "SELECT id FROM users WHERE tenant_id = $1 AND service_kind = 'system'",
        )
        .bind(site)
        .fetch_one(pool)
        .await
        .expect("the site's system account");
        if n == 1 {
            for (at, file) in FILES.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, \
                     status, created, changed) \
                     VALUES ($1::uuid, $2, $3, 'local://2026/' || $3, 'image/png', 1, 1, 1, 1)",
                )
                .bind(file)
                .bind(author)
                .bind(format!("house{at}.png"))
                .execute(pool)
                .await
                .unwrap();
            }
        }
        sqlx::query(
            "WITH made AS (INSERT INTO item (id, current_revision_id, type, title, author_id, \
                 status, fields, created, changed, item_group_id, stage_id, tenant_id, language) \
               VALUES ($1, $2, 'house', $3, $4, $5, $6, 10, 10, $1, $7, $8, 'en')) \
             INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                 tenant_id) VALUES ($2, $1, $4, $3, $5, $6, 10, $8)",
        )
        .bind(item(n))
        .bind(Uuid::now_v7())
        .bind(format!("House {n}"))
        .bind(author)
        .bind(i16::from(n != 5))
        .bind(original_fields())
        .bind(if n == 6 { seeded.stage } else { live })
        .bind(site)
        .execute(pool)
        .await
        .unwrap();
    }
    for (at, (item, language, title, fields, draft)) in (0_i64..).zip(rows()) {
        put(pool, item, language, title, &fields, 100 + at, draft).await;
    }
    // Words of an item somebody deleted.
    put(pool, item(99), "it", "Orfana", &json!({}), 100, false).await;
    seeded
}

async fn put(
    pool: &PgPool,
    item: Uuid,
    language: &str,
    title: &str,
    fields: &Value,
    at: i64,
    draft: bool,
) {
    sqlx::query(
        "INSERT INTO item_translation (item_id, language, title, fields, created, changed, \
         machine_draft) VALUES ($1, $2, $3, $4, $5, $5 + 1000, $6)",
    )
    .bind(item)
    .bind(language)
    .bind(title)
    .bind(fields)
    .bind(at)
    .bind(draft)
    .execute(pool)
    .await
    .unwrap();
}

/// Every row of the table as text, to compare a database with itself.
async fn stored(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT t::text FROM item_translation t ORDER BY item_id, language")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// How many items, versions and references there are, and what the types say.
async fn beside(pool: &PgPool) -> (i64, i64, i64, String) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM item), (SELECT count(*) FROM item_revision), \
                (SELECT count(*) FROM item_reference), \
                (SELECT string_agg(settings::text, '|' ORDER BY type) FROM item_type)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// What the release before showed of the seed's translations: the title and
/// each field of the row over the item's.
fn shown_before(fields: &Value, title: &str, original: &str) -> (String, Value) {
    let mut merged = original_fields();
    if let Some(words) = fields.as_object() {
        merged.as_object_mut().unwrap().extend(words.clone());
    }
    let title = if title.is_empty() { original } else { title };
    (title.to_string(), merged)
}

async fn app_on(db: ScratchDb) -> TestApp {
    let url = db.url();
    defer_cleanup(move || async move { drop(db) });
    Box::pin(TestApp::with_config(move |config| {
        config.database_url = url;
    }))
    .await
}

/// A page shows after the move what it showed before it, for a translation of
/// every shape; and each is one item with one version.
#[test]
fn the_move_keeps_every_word() {
    run_test(async {
        let db = before_the_move("bg167_move").await;
        let pool = db.pool().clone();
        let seeded = seed(&pool).await;
        trovato_kernel::db::run_migrations(&pool)
            .await
            .expect("the move");

        let made: Vec<(Uuid, String, i16, i64, i64, bool, i64, Uuid, Uuid)> = sqlx::query_as(
            "SELECT t.host_id, t.language::text, t.status, t.created, t.changed, r.ai_generated, \
                    (SELECT count(*) FROM item_revision v WHERE v.item_id = t.id), \
                    t.stage_id, t.tenant_id \
             FROM item t JOIN item_revision r ON r.id = t.current_revision_id AND r.item_id = t.id \
             WHERE t.kind = 8 ORDER BY t.created",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let home: Uuid = "0193a5a0-0001-7000-8000-000000000001".parse().unwrap();
        let expected: Vec<_> = (0_i64..)
            .zip(rows())
            .map(|(at, (host, language, _, _, draft))| {
                (
                    host,
                    language.to_string(),
                    1_i16,
                    100 + at,
                    1100 + at,
                    draft,
                    1_i64,
                    if host == item(6) {
                        seeded.stage
                    } else {
                        LIVE_STAGE_ID
                    },
                    if host == item(7) { seeded.site } else { home },
                )
            })
            .collect();
        assert_eq!(made, expected);

        // What each holds: no copy of a shared value, a link's title alone.
        let words = |host: Uuid, language: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Value>(
                    "SELECT fields FROM item WHERE kind = 8 AND host_id = $1 AND language = $2",
                )
                .bind(host)
                .bind(language)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            words(item(1), "it").await,
            json!({"body": {"value": "Una casa di pietra.", "format": "plain_text"},
                   "gone": "words of a field the type lost",
                   "_words": {"booking": {"title": "Prenota"}, "map": {"title": "Map"}}})
        );
        assert_eq!(
            words(item(1), "fr").await,
            json!({"photo": FILES[1], "_words": {"booking": {"title": ""}}})
        );
        assert_eq!(words(item(3), "fr").await, json!({}));
        assert_eq!(
            words(item(4), "it").await,
            json!({"_fields": "only a word"})
        );

        // The fields in which a language has a value of its own, and no other.
        let translatable: Vec<String> = sqlx::query_scalar(
            "SELECT f ->> 'field_name' FROM item_type, jsonb_array_elements(settings -> 'fields') f \
             WHERE type = 'house' AND f -> 'settings' -> 'translatable' = 'true' ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(translatable, ["booking", "map", "photo"]);

        // What a reader gets, by the function every page uses.
        let definitions: Value =
            sqlx::query_scalar("SELECT settings -> 'fields' FROM item_type WHERE type = 'house'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let definitions: Vec<trovato_sdk::types::FieldDefinition> =
            serde_json::from_value(definitions).unwrap();
        let app = app_on(db).await;
        for (host, language, title, fields, _) in rows() {
            let mut shown = Item::find_by_id(&app.db, host).await.unwrap().unwrap();
            let expected = shown_before(&fields, title, &shown.title);
            let found = app
                .state
                .items()
                .load_translation(host, language)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{host} in {language}"));
            translation::overlay(&mut shown, &found, &definitions);
            assert_eq!(
                (shown.title, shown.fields),
                expected,
                "{host} in {language}"
            );
        }

        // The references a value of its own makes.
        let kept: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 8 AND host_id = $1")
                .bind(item(99))
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(kept, 0, "words of a deleted item go with the table");
    });
}

/// The old name still answers, with the columns and types it had, and refuses
/// every write.
#[test]
fn the_old_name_is_read_and_not_written() {
    run_test(async {
        let columns = |pool: PgPool| async move {
            sqlx::query_as::<_, (String, String)>(
                "SELECT attname::text, format_type(atttypid, atttypmod) FROM pg_attribute \
                 WHERE attrelid = 'item_translation'::regclass AND attnum > 0 \
                   AND NOT attisdropped ORDER BY attname",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let db = before_the_move("bg167_view").await;
        let pool = db.pool().clone();
        seed(&pool).await;
        let before = columns(pool.clone()).await;
        trovato_kernel::db::run_migrations(&pool).await.unwrap();
        assert_eq!(columns(pool.clone()).await, before);

        // All but the one on a stage, whose readers are not Live's.
        let found: Vec<(Uuid, String, String, i64, i64, bool)> = sqlx::query_as(
            "SELECT item_id, language, title, created, changed, machine_draft \
             FROM item_translation ORDER BY created",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let expected: Vec<_> = (0_i64..)
            .zip(rows())
            .filter(|(_, row)| row.0 != item(6))
            .map(|(at, (host, language, title, _, draft))| {
                (
                    host,
                    language.to_string(),
                    title.to_string(),
                    100 + at,
                    1100 + at,
                    draft,
                )
            })
            .collect();
        assert_eq!(found, expected);

        for write in [
            "INSERT INTO item_translation (item_id, language, title, fields, created, changed) \
             SELECT item_id, 'de', title, fields, 1, 1 FROM item_translation LIMIT 1",
            "UPDATE item_translation SET title = 'x'",
            "DELETE FROM item_translation",
        ] {
            let refused = sqlx::query(write).execute(&pool).await.expect_err(write);
            assert!(refused.to_string().contains("only read"), "{refused}");
        }
        assert_eq!(stored(&pool).await.len(), expected.len());
    });
}

/// The repair of a row by the script that comes with the release.
const SCRIPT: &str = "scripts/upgrade/repair-translations.sql";

/// The first query of the entry of `UPGRADING.md` about this move.
fn the_query() -> String {
    let guide = upgrade_notes::all();
    let entry = guide
        .split("\n## ")
        .find(|entry| entry.starts_with("Translations are items"))
        .expect("the entry");
    let query = entry.split("```sql\n").nth(1).expect("a query");
    let query = query.split("```").next().unwrap().trim();
    format!(
        "SELECT what || ' ' || item || ' ' || language FROM ({}) q",
        query.trim_end_matches(';')
    )
}

/// The publish [`publish_a_deletion`] records.
const PUBLISH: &str = "03000000-0000-0000-0000-000000000003";

/// A publish that deleted "House 2" and kept what the release before kept of it:
/// `stage::undo::deletion_before` there, from the same rows of the database, in
/// the type a publish writes and an undo reads. Its translations stay in the
/// table, as they did.
async fn publish_a_deletion(pool: &PgPool) {
    let before: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('change', 'deleted', 'entity', 'item', 'title', i.title, \
             'row', to_jsonb(i), \
             'revisions', (SELECT jsonb_agg(to_jsonb(r)) FROM item_revision r \
                           WHERE r.item_id = i.id), \
             'published', '[]'::jsonb, \
             'translations', (SELECT jsonb_agg(to_jsonb(t) ORDER BY t.language) \
                              FROM item_translation t WHERE t.item_id = i.id), \
             'translation_items', '[]'::jsonb, 'aliases', '[]'::jsonb, \
             'menu_links', '[]'::jsonb, 'referenced_by', '[]'::jsonb) \
         FROM item i WHERE i.title = 'House 2'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let undo = [
        UndoEntry {
            kind: "items".to_string(),
            key: Uuid::now_v7().to_string(),
            before: Some(json!({"change": "added", "item": Uuid::now_v7()})),
        },
        UndoEntry {
            kind: "deletions".to_string(),
            key: format!("item:{}", item(2)),
            before: Some(before),
        },
    ];
    sqlx::query(
        "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, fingerprint, \
             resolution, plan, counts, items, undo) \
         SELECT $1::uuid, stage_id, 'Spring', 1, 1, '', '{}', '{}', '{}', '[]', $2 \
         FROM item WHERE title = 'House 6'",
    )
    .bind(PUBLISH)
    .bind(serde_json::to_value(undo).unwrap())
    .execute(pool)
    .await
    .unwrap();
    sqlx::raw_sql("DELETE FROM item WHERE title = 'House 2'")
        .execute(pool)
        .await
        .unwrap();
}

/// What stops the upgrade: the statement that makes it, a part of the message,
/// and the repair `UPGRADING.md` gives.
const STOPS: [(&str, &str, &str); 8] = [
    (
        "UPDATE item_translation SET title = repeat('à', 256) WHERE title = 'Casa 1'",
        "its title has 256 characters",
        SCRIPT,
    ),
    (
        "UPDATE item_translation SET language = 'de' WHERE title = 'Maison 1'",
        "the site does not have that language",
        "INSERT INTO language (id, label) VALUES ('de', 'German')",
    ),
    (
        "UPDATE item SET language = 'fr' WHERE title = 'House 3'",
        "the item is written in that language",
        SCRIPT,
    ),
    (
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, fields, \
             host_id) SELECT '03000000-0000-0000-0000-000000000001', 'comment', '', 1, author_id, \
             1, 1, stage_id, '{\"body\": {\"value\": \"said\", \"format\": \"plain_text\"}}', id \
         FROM item WHERE title = 'House 1'; \
         INSERT INTO item_translation (item_id, language, title, fields, created, changed) \
         VALUES ('03000000-0000-0000-0000-000000000001', 'it', 'detto', '{}', 1, 1)",
        "the item is a comment",
        SCRIPT,
    ),
    (
        "INSERT INTO stage_retired_copy_translation \
             (copy_id, original_id, stage_id, language, title, fields, created, changed) \
         SELECT '03000000-0000-0000-0000-000000000002', id, stage_id, 'de', 'Haus', '{}', 1, 1 \
         FROM item WHERE title = 'House 1'",
        "a translation of a retired stage copy cannot become an item",
        "INSERT INTO language (id, label) VALUES ('de', 'German')",
    ),
    (
        "INSERT INTO stage_retired_copy_translation \
             (copy_id, original_id, stage_id, language, title, fields, created, changed) \
         SELECT '03000000-0000-0000-0000-000000000002', id, stage_id, 'it', repeat('x', 300), \
                '{}', 1, 1 FROM item WHERE title = 'House 1'",
        "its title has 300 characters",
        SCRIPT,
    ),
    (
        "UPDATE item_translation SET language = 'de' WHERE title = 'Casa 2'",
        "in the undo record of a stage publish (publish 03000000-0000-0000-0000-000000000003)",
        "INSERT INTO language (id, label) VALUES ('de', 'German')",
    ),
    (
        "UPDATE item_translation SET language = 'en' WHERE title = 'Casa 2'",
        "the item is written in that language",
        "DELETE FROM stage_publish WHERE id = '03000000-0000-0000-0000-000000000003'",
    ),
];

/// A translation that cannot be an item stops the upgrade before anything
/// changed. The message says which and why, and after the repair the upgrade
/// goes on.
#[test]
fn what_cannot_be_an_item_stops_the_move() {
    run_test(async {
        for (at, (make, tells, repair)) in STOPS.into_iter().enumerate() {
            let db = before_the_move(&format!("bg167_stop{at}")).await;
            let pool = db.pool();
            seed(pool).await;
            let ask = the_query();
            let listed = async || -> Vec<String> {
                sqlx::query_scalar(sqlx::AssertSqlSafe(ask.clone()))
                    .fetch_all(pool)
                    .await
                    .expect("the query of UPGRADING.md")
            };
            assert_eq!(listed().await, Vec::<String>::new(), "nothing is wrong yet");
            sqlx::raw_sql(make).execute(pool).await.expect(make);
            if make.contains("Casa 2") {
                publish_a_deletion(pool).await;
                assert_eq!(kept_words(pool).await, ["House 2 Casa 2 /mappa"]);
            }
            assert_eq!(listed().await.len(), 1, "{tells}");
            let before = (stored(pool).await, beside(pool).await);

            let error = trovato_kernel::db::run_migrations(pool)
                .await
                .expect_err("the upgrade stops");
            let message = format!("{error:#}");
            assert!(message.contains(tells), "{tells}: {message}");
            assert_eq!((stored(pool).await, beside(pool).await), before);
            let left: Option<String> =
                sqlx::query_scalar("SELECT to_regprocedure('translation_new_id()')::text")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(left, None, "nothing of the step stays");

            if repair == SCRIPT {
                let script = std::fs::read_to_string(common::project_root().join(SCRIPT)).unwrap();
                let words = "SELECT title || fields::text FROM item_translation UNION ALL \
                             SELECT title || fields::text FROM stage_retired_copy_translation";
                let had: Vec<String> = sqlx::query_scalar(words).fetch_all(pool).await.unwrap();
                sqlx::raw_sql(sqlx::AssertSqlSafe(script))
                    .execute(pool)
                    .await
                    .expect(repair);
                let mut has: Vec<String> = sqlx::query_scalar(words).fetch_all(pool).await.unwrap();
                has.extend(
                    sqlx::query_scalar::<_, String>(
                        "SELECT title || fields::text FROM translation_set_aside",
                    )
                    .fetch_all(pool)
                    .await
                    .unwrap(),
                );
                assert!(had.iter().all(|row| has.contains(row)), "nothing is lost");
            } else {
                sqlx::raw_sql(repair).execute(pool).await.expect(repair);
            }
            assert_eq!(listed().await, Vec::<String>::new(), "repaired");
            let rows: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM item_translation t JOIN item i ON i.id = t.item_id",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            trovato_kernel::db::run_migrations(pool)
                .await
                .unwrap_or_else(|e| panic!("after the repair of {tells}: {e:#}"));
            let items: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 8")
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(items, rows, "all but those of a deleted item");
        }
    });
}

/// The query and the script of `UPGRADING.md` run on the tables of 0.107, the
/// release they are for: its items have no kind, and its publishes keep no undo
/// record.
#[test]
fn the_check_and_the_repair_run_on_the_last_release() {
    run_test(async {
        let db = ScratchDb::create("bg167_last_release").await;
        let pool = db.pool();
        migrate_to_before(pool, "item_kinds").await;
        let later: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'public' \
             AND (table_name, column_name) IN (('item', 'kind'), ('stage_publish', 'undo'))",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(later, 0, "the tables of 0.107");
        seed(pool).await;
        let listed = async || -> Vec<String> {
            let mut rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(the_query()))
                .fetch_all(pool)
                .await
                .expect("the query of UPGRADING.md");
            rows.sort();
            rows
        };
        assert_eq!(listed().await, Vec::<String>::new(), "nothing is wrong yet");
        sqlx::raw_sql(
            "UPDATE item_translation SET title = repeat('à', 256) WHERE title = 'Casa 1'; \
             UPDATE item SET language = 'fr' WHERE title = 'House 3'; \
             INSERT INTO stage_retired_copy_translation \
                 (copy_id, original_id, stage_id, language, title, fields, created, changed) \
             SELECT '03000000-0000-0000-0000-000000000002', id, stage_id, 'it', repeat('x', 300), \
                    '{}', 1, 1 FROM item WHERE title = 'House 1'",
        )
        .execute(pool)
        .await
        .unwrap();
        let wrong = [
            format!("retired stage copy {} it", item(1)),
            format!("translation {} it", item(1)),
            format!("translation {} fr", item(3)),
        ];
        assert_eq!(listed().await, wrong);

        let script = std::fs::read_to_string(common::project_root().join(SCRIPT)).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(script))
            .execute(pool)
            .await
            .expect(SCRIPT);
        assert_eq!(listed().await, Vec::<String>::new(), "repaired");
        let aside: Vec<(String, i32)> = sqlx::query_as(
            "SELECT why, length(title) FROM translation_set_aside ORDER BY why, length(title)",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let aside: Vec<_> = aside.iter().map(|(why, n)| (why.as_str(), *n)).collect();
        assert_eq!(
            aside,
            [
                ("in the language of the item", 8),
                ("its title was cut", 256),
                ("its title was cut", 300),
            ],
            "every word is kept"
        );
    });
}

/// The words of undo records, by the query `UPGRADING.md` gives to save them
/// before a record is pruned.
async fn kept_words(pool: &PgPool) -> Vec<String> {
    let query = guide_query("AS publish, p.stage_label");
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT concat_ws(' ', item, title, fields #>> '{{map,uri}}') FROM ({query}) q"
    )))
    .fetch_all(pool)
    .await
    .expect("the query of UPGRADING.md")
}

/// The query of `UPGRADING.md` with `part` in it, without its semicolon.
fn guide_query(part: &str) -> String {
    let guide = upgrade_notes::all();
    let query = guide.split("```sql\n").find(|q| {
        let query = q.split("```").next().unwrap_or_default();
        query.contains(part)
    });
    let query = query.expect(part).split("```").next().unwrap().trim();
    query.trim_end_matches(';').to_string()
}

/// A publish that was undone is not undone again, so what its record holds
/// stops nothing.
#[test]
fn the_record_of_an_undone_publish_stops_nothing() {
    run_test(async {
        let db = before_the_move("bg167_undone").await;
        let pool = db.pool();
        seed(pool).await;
        sqlx::raw_sql("UPDATE item_translation SET language = 'de' WHERE title = 'Casa 2'")
            .execute(pool)
            .await
            .unwrap();
        publish_a_deletion(pool).await;
        sqlx::raw_sql("UPDATE stage_publish SET undone_by = gen_random_uuid()")
            .execute(pool)
            .await
            .unwrap();
        let listed: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(the_query()))
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(listed, Vec::<String>::new());
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("the upgrade goes on");
    });
}

/// The repair script keeps every column of a row it takes away.
#[test]
fn the_repair_keeps_the_whole_row() {
    run_test(async {
        let db = before_the_move("bg167_aside").await;
        let pool = db.pool();
        seed(pool).await;
        sqlx::raw_sql(
            "UPDATE item SET language = 'it' WHERE title = 'House 1'; \
             INSERT INTO stage_retired_copy_translation \
                 (copy_id, original_id, stage_id, language, title, fields, created, changed) \
             SELECT '03000000-0000-0000-0000-000000000002', id, stage_id, 'it', 'Copia', '{}', \
                    5, 6 FROM item WHERE title = 'House 1'",
        )
        .execute(pool)
        .await
        .unwrap();
        let rows = |table: &str, title: &str| {
            format!(
                "SELECT to_jsonb(t) - ARRAY['item_id', 'original_id', 'tenant_id', 'set_aside', \
                     'why', 'stored_in'] FROM {table} t WHERE title = '{title}'"
            )
        };
        let mut had: Vec<Value> = Vec::new();
        for (table, title) in [
            ("item_translation", "Casa 1"),
            ("stage_retired_copy_translation", "Copia"),
        ] {
            had.push(
                sqlx::query_scalar(sqlx::AssertSqlSafe(rows(table, title)))
                    .fetch_one(pool)
                    .await
                    .unwrap(),
            );
        }
        let script = std::fs::read_to_string(common::project_root().join(SCRIPT)).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(script))
            .execute(pool)
            .await
            .unwrap();
        for (had, title) in had.iter().zip(["Casa 1", "Copia"]) {
            let aside: Value =
                sqlx::query_scalar(sqlx::AssertSqlSafe(rows("translation_set_aside", title)))
                    .fetch_one(pool)
                    .await
                    .unwrap();
            for (column, value) in had.as_object().unwrap() {
                assert_eq!(&aside[column], value, "{title}: {column}");
            }
        }
    });
}

/// The names of the variants of `trovato_sdk::types::FieldType`, from its source:
/// the enum is `non_exhaustive`, so no `match` here would miss a new one.
fn field_type_names() -> Vec<String> {
    let source = common::project_root().join("crates/plugin-sdk/src/types.rs");
    let source = std::fs::read_to_string(source).unwrap();
    let body = source.split("pub enum FieldType {").nth(1).unwrap();
    let body = body.split("\n}").next().unwrap();
    body.lines()
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| line.starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|line| {
            line.chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect()
        })
        .collect()
}

/// The database and the kernel agree on how much of a field a translation has,
/// for every type of field in every spelling the kernel reads, with the
/// setting and without.
#[test]
fn the_database_reads_a_fields_type_as_the_kernel_does() {
    run_test(async {
        let db = before_the_move("bg167_part").await;
        let pool = db.pool();
        trovato_kernel::db::run_migrations(pool).await.unwrap();
        let names = field_type_names();
        assert!(names.len() >= 18, "{names:?}");
        let mut spelled = 0;
        for name in names {
            let settings = json!({"max_length": null, "allowed_types": [], "min_items": null,
                                  "max_items": null, "kind": "a:b"});
            let mut read = 0;
            for spelling in [
                json!(name),
                json!({ (name.as_str()): null }),
                json!({ (name.as_str()): "other" }),
                json!({ (name.as_str()): settings }),
            ] {
                if serde_json::from_value::<FieldType>(spelling.clone()).is_err() {
                    continue;
                }
                read += 1;
                for set in [
                    json!({}),
                    json!({"translatable": true}),
                    json!({"translatable": false}),
                ] {
                    let definition = json!({"field_name": "f", "label": "F",
                                            "field_type": spelling, "settings": set});
                    let field: FieldDefinition =
                        serde_json::from_value(definition.clone()).unwrap();
                    let kernel = match translation::Part::of(&field) {
                        translation::Part::Whole => "whole",
                        translation::Part::Title => "title",
                        translation::Part::Shared => "shared",
                    };
                    let database: String = sqlx::query_scalar("SELECT translation_part($1)")
                        .bind(&definition)
                        .fetch_one(pool)
                        .await
                        .unwrap();
                    assert_eq!(database, kernel, "{definition}");
                }
            }
            assert!(read > 0, "no spelling of {name} is known here");
            spelled += read;
        }
        assert!(spelled > 20, "both spellings of the types without settings");
    });
}

/// The database and the kernel agree on which names of a translation's fields a
/// page shows: whether a file is opened is the one's to say, and what is on the
/// page the other's. A name that starts with `_` is no field.
#[test]
fn the_database_shows_what_the_page_shows() {
    run_test(async {
        let db = before_the_move("bg167_shows").await;
        let pool = db.pool();
        trovato_kernel::db::run_migrations(pool).await.unwrap();
        let fields = json!([
            {"field_name": "body", "label": "Body", "field_type": "TextLong"},
            {"field_name": "price", "label": "Price", "field_type": "Integer"},
            {"field_name": "map", "label": "Map", "field_type": "Link"},
            {"field_name": "photo", "label": "Photo", "field_type": "File",
             "settings": {"translatable": true}},
            {"field_name": "_odd", "label": "Odd", "field_type": "TextLong"}
        ]);
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) \
             VALUES ('shows', 'Shows', 'core', jsonb_build_object('fields', $1::jsonb))",
        )
        .bind(&fields)
        .execute(pool)
        .await
        .unwrap();
        let definitions: Vec<FieldDefinition> = serde_json::from_value(fields).unwrap();
        for (name, expected) in [
            ("body", true),
            ("photo", true),
            ("gone", true),
            ("price", false),
            ("map", false),
            ("_odd", false),
            ("_words", false),
            ("_fields", false),
            ("_", false),
        ] {
            let mut page = json!({});
            translation::overlay_words(&mut page, &json!({ (name): "own" }), &definitions);
            assert_eq!(page.get(name).is_some(), expected, "the page: {name}");
            let database: bool = sqlx::query_scalar(
                "SELECT translation_shows('shows', '0193a5a0-0001-7000-8000-000000000001', $1)",
            )
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(database, expected, "the database: {name}");
        }
    });
}

/// The stock page type spells its body's type `{"TextLong": null}`. A body is
/// each language's own in it: one that equals the original's is kept, so that a
/// later edit of the original does not change it, and one that differs turns no
/// setting on. A file and a list of links in that spelling are read too: the
/// file is a use of its media item, and a list that equals the original's is a
/// copy.
#[test]
fn the_other_spelling_of_a_type_is_read_too() {
    run_test(async {
        let db = before_the_move("bg167_spelling").await;
        let pool = db.pool();
        seed(pool).await;
        let stock: Value = sqlx::query_scalar(
            "SELECT settings #> '{fields,0,field_type}' FROM item_type \
                                WHERE type = 'page'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(stock, json!({"TextLong": null}), "as the kernel seeds it");
        let folder = json!([
            {"field_name": "scan", "label": "Scan", "field_type": {"File": null}},
            {"field_name": "links", "label": "Links", "field_type": {"Link": null},
             "cardinality": -1}
        ]);
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) VALUES \
                 ('folder', 'Folder', 'core', jsonb_build_object('fields', $1::jsonb)), \
                 ('picture', 'Picture', 'core', '{\"fields\": [{\"field_name\": \"file\", \
                  \"label\": \"File\", \"field_type\": \"File\"}], \"media\": \
                  {\"source\": \"image\", \"source_field\": \"file\"}}')",
        )
        .bind(folder)
        .execute(pool)
        .await
        .unwrap();
        let add = async |n: u32, item_type: &str, kind: i16, fields: Value| {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
                     item_group_id, stage_id, language, kind) \
                 SELECT $1, $2, $2, author_id, 1, $3, 1, 1, $1, stage_id, 'en', $4 \
                 FROM item WHERE title = 'House 1'",
            )
            .bind(item(n))
            .bind(item_type)
            .bind(fields)
            .bind(kind)
            .execute(pool)
            .await
            .unwrap();
        };
        let body = |text: &str| json!({"body": {"value": text, "format": "plain_text"}});
        let links = json!([{"uri": "/a", "title": "A"}, {"uri": "/b"}]);
        add(20, "page", 0, body("The same words")).await;
        add(21, "picture", 5, json!({"file": FILES[1]})).await;
        add(22, "folder", 0, json!({"scan": FILES[0], "links": links})).await;
        sqlx::query("UPDATE file_managed SET media_id = $1 WHERE id = $2::uuid")
            .bind(item(21))
            .bind(FILES[1])
            .execute(pool)
            .await
            .unwrap();
        let own = json!({"scan": FILES[1], "links": links});
        put(
            pool,
            item(20),
            "it",
            "Pagina",
            &body("The same words"),
            1,
            false,
        )
        .await;
        put(pool, item(20), "fr", "Page", &body("Autre chose"), 1, false).await;
        put(pool, item(22), "it", "Cartella", &own, 1, false).await;

        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("the move");
        let words = async |n: u32, language: &str| -> Value {
            sqlx::query_scalar(
                "SELECT fields FROM item WHERE kind = 8 AND host_id = $1 AND language = $2",
            )
            .bind(item(n))
            .bind(language)
            .fetch_one(pool)
            .await
            .unwrap()
        };
        assert_eq!(words(20, "it").await, body("The same words"), "kept");
        assert_eq!(words(20, "fr").await, body("Autre chose"));
        assert_eq!(words(22, "it").await, json!({"scan": FILES[1]}));
        let turned: Vec<String> = sqlx::query_scalar(
            "SELECT type || '.' || (f ->> 'field_name') FROM item_type, \
                 jsonb_array_elements(settings -> 'fields') f \
             WHERE type IN ('page', 'folder') AND f -> 'settings' -> 'translatable' = 'true'",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(turned, ["folder.scan"], "the only value that differs");
        let uses: Vec<String> = sqlx::query_scalar(
            "SELECT r.field FROM item_reference r JOIN item w ON w.id = r.source_id \
             WHERE w.host_id = $1 AND w.kind = 8 AND r.target_id = $2",
        )
        .bind(item(22))
        .bind(item(21))
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(uses, ["scan"]);
    });
}

/// The query of `UPGRADING.md` about files lists each one that the upgrade
/// opens to visitors, and no other: on the last release, whose tables it is
/// for, and by the line it gives for a database that is past them.
#[test]
fn the_files_the_upgrade_opens_are_listed_before_it() {
    run_test(async {
        let db = ScratchDb::create("bg167_files").await;
        let pool = db.pool();
        migrate_to_before(pool, "stage_publish_undo").await;
        seed(pool).await;
        let add = async |n: u32, status: i16| -> String {
            sqlx::query(
                "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, \
                     status, created, changed) \
                 SELECT $1, owner_id, $2, 'local://2026/' || $2, filemime, 1, 1, 1, 1 \
                 FROM file_managed LIMIT 1",
            )
            .bind(item(n))
            .bind(format!("{n}.png"))
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "WITH made AS (INSERT INTO item (id, current_revision_id, type, title, author_id, \
                     status, fields, created, changed, item_group_id, stage_id, language) \
                   SELECT $1, $5, 'house', $2, author_id, $3, $4, 1, 1, $1, stage_id, 'en' \
                   FROM item WHERE title = 'House 1'), \
                 uses AS (INSERT INTO file_reference (file_id, item_id) SELECT $1, $1) \
                 INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
                 SELECT $5, $1, author_id, $2, $3, $4, 1 FROM item WHERE title = 'House 1'",
            )
            .bind(item(n))
            .bind(format!("Holder {n}"))
            .bind(status)
            .bind(json!({ "photo": item(n) }))
            .bind(Uuid::now_v7())
            .execute(pool)
            .await
            .unwrap();
            format!("/files/2026/{n}.png")
        };
        // One an unpublished item uses, one a published item uses, and one
        // more unpublished; each in a translation of a published house.
        let hidden = add(30, 0).await;
        let open = add(31, 1).await;
        add(32, 0).await;
        // What the later names of a file say, and a row that is a list.
        for n in 33..=38 {
            add(n, 0).await;
        }
        let list = json!([format!("<img src=\"/files/2026/38.png\">")]);
        put(pool, item(31), "fr", "Liste", &list, 1, false).await;
        let text = format!("<img src=\"{hidden}\"><a href=\"{open}\">x</a>");
        let its = json!({"body": {"value": text, "format": "plain_text"}, "photo": item(32).simple().to_string()});
        put(pool, item(4), "fr", "Maison 4", &its, 1, false).await;

        let query = guide_query("WITH uses (file, item)");
        let listed = async |query: &str| -> Vec<(String, String, String, Option<String>)> {
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT title::text, field::text, file::text, used_by FROM ({query}) q \
                 ORDER BY 1, 2, 3"
            )))
            .fetch_all(pool)
            .await
            .expect("the query of UPGRADING.md")
        };
        let row = |title: &str, field: &str, file: &str, by: Option<&str>| {
            (
                title.to_string(),
                field.to_string(),
                file.to_string(),
                by.map(str::to_string),
            )
        };
        let expected = [
            // The photo that only the French of the first house has.
            row("House 1", "photo", "house1.png", None),
            row("House 4", "body", "30.png", Some("Holder 30")),
            row("House 4", "photo", "32.png", Some("Holder 32")),
        ];
        // The seed writes the items alone; a save of them wrote these.
        sqlx::raw_sql(
            "INSERT INTO file_reference (file_id, item_id) \
             SELECT (fields ->> 'photo')::uuid, id FROM item WHERE title LIKE 'House %'",
        )
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(listed(&query).await, expected);

        // The same after the migrations before the move, by the other line.
        let (this, other) = query
            .split_once("  -- 0.108 has no such table: ")
            .map(|(before, after)| {
                let (line, rest) = after.split_once('\n').unwrap();
                let head = before.split_once("  SELECT file_id").unwrap().0;
                (before, format!("{head}{line}\n{rest}"))
            })
            .expect("the line for a database that is past 0.107");
        assert!(this.contains("file_reference"));
        assert!(other.contains("-- 0.108 has these too: "));
        let other = other.replace("-- 0.108 has these too: ", "");
        migrate_to_before(pool, MOVE).await;
        assert_eq!(listed(&other).await, expected);

        // A database past 0.107 has more names for a file: its media item's
        // id, as each kind of field writes it, and a hosted site's address.
        let media = async |n: u32| -> Uuid {
            sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
                .bind(item(n))
                .fetch_one(pool)
                .await
                .unwrap()
        };
        let mut fields = house_fields();
        for name in ["cover", "cover_object", "cover_plain"] {
            fields
                .as_array_mut()
                .unwrap()
                .push(json!({"field_name": name, "label": name, "field_type": "Media"}));
        }
        sqlx::query(
            "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', $1) \
             WHERE type = 'house'",
        )
        .bind(fields)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("UPDATE file_managed SET public_path = '/files/hosted/37.png' WHERE id = $1")
            .bind(item(37))
            .execute(pool)
            .await
            .unwrap();
        let its = json!({
            "cover": media(33).await,
            "cover_object": {"target_id": media(34).await},
            "cover_plain": media(35).await.simple().to_string(),
            "map": {"target_item": media(36).await, "title": "Mappa"},
            "body": {"value": "<img src=\"/files/hosted/37.png\">", "format": "plain_text"}
        });
        put(pool, item(2), "fr", "Maison 2", &its, 1, false).await;
        let mut expected = expected.to_vec();
        for (at, (field, n)) in (1..).zip([
            ("body", 37),
            ("cover", 33),
            ("cover_object", 34),
            ("cover_plain", 35),
            ("map", 36),
        ]) {
            let by = format!("Holder {n}");
            expected.insert(at, row("House 2", field, &format!("{n}.png"), Some(&by)));
        }
        assert_eq!(listed(&other).await, expected);

        // And those are what the move opens.
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("the move");
        let opened: Vec<String> = sqlx::query_scalar(
            "SELECT f.filename FROM file_managed f \
             JOIN item_reference r ON r.target_id = f.media_id \
             JOIN item w ON w.id = r.source_id AND w.kind = 8 JOIN item o ON o.id = w.host_id \
             WHERE o.status = 1 AND translation_shows(o.type, o.tenant_id, r.field) \
               AND NOT EXISTS (SELECT 1 FROM item_reference h \
                 JOIN item i ON i.id = h.source_id \
                 WHERE h.target_id = f.media_id AND i.kind = 0 AND i.status = 1) ORDER BY 1",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let mut listed: Vec<String> = expected.into_iter().map(|row| row.2).collect();
        listed.sort();
        assert_eq!(opened, listed);
    });
}

/// A view, a foreign key or a function of the site's own on the table would
/// stop its removal, after every translation had moved. The first step finds
/// them and names them, the query of `UPGRADING.md` lists them, and once they
/// are gone the upgrade goes on.
#[test]
fn what_hangs_on_the_table_stops_the_move_at_once() {
    run_test(async {
        let db = before_the_move("bg167_hang").await;
        let pool = db.pool();
        seed(pool).await;
        let guide = upgrade_notes::all();
        let ask = guide
            .split("```sql\n")
            .find(|q| q.contains("pg_describe_object"))
            .and_then(|q| q.split("```").next())
            .expect("the query of UPGRADING.md")
            .to_string();
        let listed = async || -> Vec<String> {
            sqlx::query_scalar(sqlx::AssertSqlSafe(ask.clone()))
                .fetch_all(pool)
                .await
                .expect("the query runs")
        };
        assert_eq!(
            listed().await,
            Vec::<String>::new(),
            "a stock site has none"
        );
        for (make, tells, undo) in [
            (
                "CREATE VIEW my_words AS SELECT item_id, title FROM item_translation",
                "view my_words",
                "DROP VIEW my_words",
            ),
            (
                "CREATE MATERIALIZED VIEW my_titles AS SELECT title FROM item_translation",
                "materialized view my_titles",
                "DROP MATERIALIZED VIEW my_titles",
            ),
            (
                "CREATE TABLE my_notes (item_id UUID, language VARCHAR(12), \
                     FOREIGN KEY (item_id, language) REFERENCES item_translation)",
                "on table my_notes",
                "DROP TABLE my_notes",
            ),
            (
                "CREATE FUNCTION my_title(t item_translation) RETURNS text \
                     LANGUAGE sql AS 'SELECT t.title'",
                "function my_title(item_translation)",
                "DROP FUNCTION my_title(item_translation)",
            ),
            (
                "CREATE TABLE my_child () INHERITS (item_translation)",
                "table my_child",
                "DROP TABLE my_child",
            ),
        ] {
            sqlx::raw_sql(make).execute(pool).await.expect(make);
            // Without `CASCADE` the table cannot go: what the check is for.
            let error = sqlx::raw_sql("DROP TABLE item_translation")
                .execute(pool)
                .await
                .expect_err(tells);
            assert!(
                error.to_string().contains("other objects depend"),
                "{error}"
            );
            let named = listed().await;
            assert_eq!(named.len(), 1, "{tells}: {named:?}");
            assert!(named[0].contains(tells), "{tells}: {named:?}");
            let before = (stored(pool).await, beside(pool).await);
            let error = trovato_kernel::db::run_migrations(pool)
                .await
                .expect_err("the upgrade stops");
            let message = format!("{error:#}");
            assert!(message.contains(&named[0]), "{tells}: {message}");
            assert_eq!((stored(pool).await, beside(pool).await), before);
            sqlx::raw_sql(undo).execute(pool).await.expect(undo);
        }
        assert_eq!(listed().await, Vec::<String>::new());
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("the upgrade goes on");
    });
}

/// A move that stopped in its second batch keeps the first, loses nothing of
/// the table, and goes on from there when the upgrade is started again.
#[test]
fn a_stopped_move_goes_on_where_it_stopped() {
    run_test(async {
        let db = before_the_move("bg167_resume").await;
        let pool = db.pool();
        seed(pool).await;
        sqlx::raw_sql(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
                 item_group_id, stage_id, language) \
             SELECT ('05' || lpad(to_hex(n), 30, '0'))::uuid, 'house', 'Many ' || n, i.author_id, 1, \
                    i.fields, 1, 1, ('05' || lpad(to_hex(n), 30, '0'))::uuid, i.stage_id, 'en' \
             FROM item i, generate_series(1, 250) n WHERE i.title = 'House 1'; \
             INSERT INTO item_translation (item_id, language, title, fields, created, changed) \
             SELECT id, 'it', replace(title, 'Many', 'Molte'), \
                    jsonb_build_object('tagline', md5(title)), 7, 8 \
             FROM item WHERE title LIKE 'Many %'; \
             CREATE FUNCTION bg167_stop() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'stopped by the test'; END $$; \
             CREATE TRIGGER bg167_stop BEFORE INSERT ON item FOR EACH ROW \
             WHEN (NEW.title = 'Molte 240') EXECUTE FUNCTION bg167_stop();",
        )
        .execute(pool)
        .await
        .unwrap();
        let before = stored(pool).await;

        // The move with batches of 100 stops in its third; the upgrade's own,
        // started on what that left, stops at the same translation.
        migrate_kernel_to_before(pool, &format!("{MOVE}_move")).await;
        for upgrade in [false, true] {
            let error = if upgrade {
                trovato_kernel::db::run_migrations(pool)
                    .await
                    .expect_err("stopped")
            } else {
                sqlx::raw_sql("CALL translations_into_items(100)")
                    .execute(pool)
                    .await
                    .expect_err("stopped")
                    .into()
            };
            assert!(
                format!("{error:#}").contains("stopped by the test"),
                "{error:#}"
            );
            let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 8")
                .fetch_one(pool)
                .await
                .unwrap();
            // The one of a deleted item is among the first 200 and is passed.
            assert_eq!(moved, 199, "the first batches stay");
            assert_eq!(stored(pool).await, before, "and every row of the table");
        }
        let write = sqlx::query("UPDATE item_translation SET title = 'x'")
            .execute(pool)
            .await
            .expect_err("nothing is written behind the move");
        assert!(write.to_string().contains("only read"), "{write}");

        sqlx::raw_sql("DROP TRIGGER bg167_stop ON item; DROP FUNCTION bg167_stop();")
            .execute(pool)
            .await
            .unwrap();
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("started again");
        let (items, versions, right): (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), (SELECT count(*) FROM item_revision r JOIN item i ON i.id = r.item_id \
                               WHERE i.kind = 8), \
                    count(*) FILTER (WHERE t.title = replace(o.title, 'Many', 'Molte') \
                                       AND t.fields = jsonb_build_object('tagline', md5(o.title))) \
             FROM item t JOIN item o ON o.id = t.host_id WHERE t.kind = 8",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!((items, versions), (259, 259), "one version each");
        assert_eq!(right, 250, "each with its own words");
    });
}
