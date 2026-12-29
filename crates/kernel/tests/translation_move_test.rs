#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every stored translation becomes an item (BG167): the migration, what stops
//! it, and what a reader and a writer of the old name find after it.
//!
//! Each test has a database of its own, brought to just before the move and
//! given translations in the old table.

mod common;

use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::content::translation;
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// The first of the three files of the move.
const MOVE: &str = "incompatible_translations_into_items";

/// Migrate `pool` to just before the translations move, with the table as the
/// plugin of that release made it.
async fn migrate_to_before_the_move(pool: &PgPool) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == MOVE)
        .map(|m| m.version)
        .expect("the migration that moves the translations");
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator
        .run(pool)
        .await
        .expect("migrate to before the move");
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
    let stage = Stage::create(
        pool,
        CreateStage {
            label: "Spring".to_string(),
            machine_name: "spring".to_string(),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .unwrap();
    let seeded = Seed {
        stage: stage.id,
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
        let db = ScratchDb::create("bg167_move").await;
        let pool = db.pool().clone();
        migrate_to_before_the_move(&pool).await;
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
        let db = ScratchDb::create("bg167_view").await;
        let pool = db.pool().clone();
        migrate_to_before_the_move(&pool).await;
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
    let guide = std::fs::read_to_string(common::project_root().join("UPGRADING.md")).unwrap();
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
        "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, fingerprint, \
             resolution, plan, counts, items) SELECT '03000000-0000-0000-0000-000000000003', \
             stage_id, 'Spring', 1, 1, '', '{}', '{}', '{}', jsonb_build_array(jsonb_build_object( \
             'entity', 'item', 'row', jsonb_build_object('id', gen_random_uuid(), 'language', 'en', 'kind', 0), \
             'translations', '[{\"language\": \"de\", \"title\": \"Haus\"}]'::jsonb)) \
         FROM item WHERE title = 'House 6'",
        "in the undo record of a stage publish (publish 03000000-0000-0000-0000-000000000003)",
        "INSERT INTO language (id, label) VALUES ('de', 'German')",
    ),
    (
        "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, fingerprint, \
             resolution, plan, counts, items) SELECT '03000000-0000-0000-0000-000000000003', \
             stage_id, 'Spring', 1, 1, '', '{}', '{}', '{}', jsonb_build_array(jsonb_build_object( \
             'entity', 'item', 'row', jsonb_build_object('id', gen_random_uuid(), 'language', 'en', 'kind', 0), \
             'translations', '[{\"language\": \"en\", \"title\": \"House\"}]'::jsonb)) \
         FROM item WHERE title = 'House 6'",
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
            let db = ScratchDb::create(&format!("bg167_stop{at}")).await;
            let pool = db.pool();
            migrate_to_before_the_move(pool).await;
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
            let rows = stored(pool).await.len();
            trovato_kernel::db::run_migrations(pool)
                .await
                .unwrap_or_else(|e| panic!("after the repair of {tells}: {e:#}"));
            let items: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 8")
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(
                items,
                i64::try_from(rows).unwrap() - 1,
                "all but the orphan"
            );
        }
    });
}

/// A view, a foreign key or a function of the site's own on the table would
/// stop its removal, after every translation had moved. The first step finds
/// them and names them, the query of `UPGRADING.md` lists them, and once they
/// are gone the upgrade goes on.
#[test]
fn what_hangs_on_the_table_stops_the_move_at_once() {
    run_test(async {
        let db = ScratchDb::create("bg167_hang").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        seed(pool).await;
        let guide = std::fs::read_to_string(common::project_root().join("UPGRADING.md")).unwrap();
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
        let db = ScratchDb::create("bg167_resume").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        seed(pool).await;
        sqlx::raw_sql(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
                 item_group_id, stage_id, language) \
             SELECT ('05' || lpad(to_hex(n), 30, '0'))::uuid, 'house', 'Many ' || n, i.author_id, 1, \
                    i.fields, 1, 1, ('05' || lpad(to_hex(n), 30, '0'))::uuid, i.stage_id, 'en' \
             FROM item i, generate_series(1, 10500) n WHERE i.title = 'House 1'; \
             INSERT INTO item_translation (item_id, language, title, fields, created, changed) \
             SELECT id, 'it', replace(title, 'Many', 'Molte'), \
                    jsonb_build_object('tagline', md5(title)), 7, 8 \
             FROM item WHERE title LIKE 'Many %'; \
             CREATE FUNCTION bg167_stop() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'stopped by the test'; END $$; \
             CREATE TRIGGER bg167_stop BEFORE INSERT ON item FOR EACH ROW \
             WHEN (NEW.title = 'Molte 10400') EXECUTE FUNCTION bg167_stop();",
        )
        .execute(pool)
        .await
        .unwrap();
        let before = stored(pool).await;

        let error = trovato_kernel::db::run_migrations(pool)
            .await
            .expect_err("stopped");
        assert!(
            format!("{error:#}").contains("stopped by the test"),
            "{error:#}"
        );
        let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 8")
            .fetch_one(pool)
            .await
            .unwrap();
        // The one of a deleted item is among the first 10,000 and is passed.
        assert_eq!(moved, 9_999, "the first batch stays");
        assert_eq!(stored(pool).await, before, "and every row of the table");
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
        assert_eq!((items, versions), (10_509, 10_509), "one version each");
        assert_eq!(right, 10_500, "each with its own words");
    });
}
