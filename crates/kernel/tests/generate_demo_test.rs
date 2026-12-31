#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato generate --demo themes` (BG27fa): the seven demo sites every
//! theme's screenshots and accessibility checks read, written once, into an
//! empty database only.
//!
//! Each run gets its own scratch database and uploads directory, both removed
//! at the end, since the demo refuses a database that holds anything.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use common::{TestApp, run_test};
use trovato_kernel::generate::demo::{self, Demo};
use trovato_test_utils::ScratchDb;

const PASSWORD: &str = "demo-test-password-0";

/// An app on a migrated scratch database of its own, with its own uploads
/// directory; both go when the first two are dropped.
async fn app(label: &str) -> (ScratchDb, tempfile::TempDir, TestApp) {
    ScratchDb::drop_stale(label).await;
    let db = ScratchDb::create(label).await;
    trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
    let uploads = tempfile::tempdir().unwrap();
    let (url, dir) = (db.url(), uploads.path().to_path_buf());
    let app = TestApp::with_config(|c| {
        c.database_url = url;
        c.uploads_dir = dir;
    })
    .await;
    (db, uploads, app)
}

/// A demo site's posts, by what each holds.
#[derive(Debug, PartialEq, Eq)]
struct Site {
    posts: i64,
    authors: i64,
    years: i64,
    with_image: i64,
    with_place_conditions_position: i64,
    sticky: i64,
    categories: i64,
    deepest_comment: i32,
    most_comments: i32,
}

async fn site(pool: &sqlx::PgPool, host: &str) -> Site {
    let row: (i64, i64, i64, i64, i64, i64, i64, i32, i32) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT i.author_id), \
           count(DISTINCT extract(year FROM to_timestamp(i.created))), \
           count(*) FILTER (WHERE i.fields ? 'field_image'), \
           count(*) FILTER (WHERE i.fields ?& ARRAY['field_place', 'field_conditions', \
             'field_position']), \
           count(*) FILTER (WHERE i.sticky = 1), \
           (SELECT count(*) FROM category_tag_rows t WHERE t.tenant_id = d.tenant_id), \
           COALESCE((SELECT max(c.depth) FROM comment c WHERE c.tenant_id = d.tenant_id), 0)::int, \
           COALESCE((SELECT max(a.value) FROM item_aggregate a JOIN item h ON h.id::text = a.key \
             WHERE a.name = 'comments' AND a.scope = 'public' \
             AND h.tenant_id = d.tenant_id), 0)::int \
         FROM tenant_domain d JOIN item i ON i.tenant_id = d.tenant_id \
         WHERE d.hostname = $1 AND i.type = $2 GROUP BY d.tenant_id",
    )
    .bind(host)
    .bind(demo::ITEM_TYPE)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("{host}: {e}"));
    Site {
        posts: row.0,
        authors: row.1,
        years: row.2,
        with_image: row.3,
        with_place_conditions_position: row.4,
        sticky: row.5,
        categories: row.6,
        deepest_comment: row.7,
        most_comments: row.8,
    }
}

/// How many rows of each kind the database holds.
async fn rows(pool: &sqlx::PgPool) -> Vec<i64> {
    let mut counts = Vec::new();
    for table in [
        "users",
        "tenant",
        "item",
        "comment",
        "file_managed",
        "category_tag",
    ] {
        counts.push(
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(pool)
                .await
                .unwrap(),
        );
    }
    counts
}

/// On an empty database the demo writes the seven sites with what each is
/// for; a second run writes nothing.
#[test]
fn the_demo_writes_seven_sites_once() {
    run_test(async {
        let (_db, _uploads, app) = app("demo").await;
        let assets = common::project_root().join("assets/demo");
        let pool = &app.db;

        let report = demo::seed(&app.state, Demo::Themes, &assets, PASSWORD, None)
            .await
            .expect("the demo on an empty database");
        assert!(!report.already_present);

        let sailing = site(pool, "sailing.demo.test").await;
        assert!(sailing.posts >= 12, "{sailing:?}");
        assert!(sailing.with_place_conditions_position >= 12, "{sailing:?}");

        let family = site(pool, "family.demo.test").await;
        assert!(family.posts > 30, "{family:?}");
        assert_eq!(family.authors, 2, "{family:?}");
        assert!(family.years >= 3, "{family:?}");
        assert_eq!(family.deepest_comment, 6, "a thread six deep: {family:?}");
        let avatars: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM users u JOIN file_managed f ON f.id::text = u.data->>'avatar' \
             WHERE u.name IN ('marta', 'luca')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(avatars, 2, "both family authors have an avatar");

        let kernel = site(pool, "kernel.demo.test").await;
        assert_eq!(kernel.most_comments, 40, "{kernel:?}");
        let bodies = |pattern: &'static str| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM item i JOIN tenant_domain d ON d.tenant_id = i.tenant_id \
                 WHERE d.hostname = 'kernel.demo.test' AND i.fields->'field_body'->>'value' ~ $1",
            )
            .bind(pattern)
            .fetch_one(pool)
            .await
            .unwrap()
        };
        assert!(
            bodies(r#"<code class="language-diff">"#).await > 0,
            "a diff"
        );
        assert!(
            bodies("(?s)<blockquote>.*<blockquote>.*<blockquote>").await > 0,
            "mail three deep"
        );

        let photos = site(pool, "photos.demo.test").await;
        assert_eq!((photos.posts, photos.with_image), (24, 24), "{photos:?}");
        let files: Vec<String> = sqlx::query_scalar(
            "SELECT f.filename FROM item i JOIN tenant_domain d ON d.tenant_id = i.tenant_id \
             JOIN file_managed f ON f.id::text = i.fields->>'field_image' \
             WHERE d.hostname = 'photos.demo.test'",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let mut shapes = std::collections::BTreeMap::new();
        for file in files {
            let (width, height) = image::image_dimensions(assets.join(&file)).unwrap();
            *shapes.entry(width.cmp(&height)).or_insert(0) += 1;
        }
        assert_eq!(
            shapes.into_values().collect::<Vec<_>>(),
            [8, 8, 8],
            "tall, square and wide"
        );

        let magazine = site(pool, "magazine.demo.test").await;
        assert_eq!(
            (magazine.authors, magazine.categories, magazine.sticky),
            (3, 4, 1),
            "{magazine:?}"
        );
        let misplaced: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM category_tag_rows t JOIN category_tag_hierarchy h ON h.tag_id = t.id \
             WHERE t.category_id = 'tags' AND h.tenant_id <> t.tenant_id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            misplaced, 0,
            "each tag's hierarchy row is in the tag's site"
        );

        // The farm stay (B244a): its posts and gallery photos, four price
        // items, its `venue` variable and the booking page's alias in both
        // languages.
        let venue = site(pool, "venue.demo.test").await;
        assert_eq!(
            (venue.posts, venue.with_image, venue.sticky),
            (10, 8, 1),
            "{venue:?}"
        );
        let (prices, has_venue, book_aliases): (i64, bool, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM item i WHERE i.tenant_id = d.tenant_id \
               AND i.type = 'price'), \
               EXISTS (SELECT 1 FROM site_config c WHERE c.tenant_id = d.tenant_id \
               AND c.key = 'venue'), \
               (SELECT count(*) FROM url_alias a WHERE a.tenant_id = d.tenant_id \
               AND a.alias = '/book') \
             FROM tenant_domain d WHERE d.hostname = 'venue.demo.test'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            (prices, has_venue, book_aliases),
            (4, true, 2),
            "four prices, the venue, /book in English and Italian"
        );

        // The project site: a ten page `docs` menu and its three docs tiles.
        let (docs_links, docs_tiles): (i64, i64) = sqlx::query_as(common::menu_links::sql(
            "SELECT (SELECT count(*) FROM {links} m WHERE m.tenant_id = d.tenant_id \
               AND m.menu_name = 'docs'), \
               (SELECT count(*) FROM tile_placement p JOIN item i ON i.id = p.tile_id \
               WHERE p.tenant_id = d.tenant_id AND i.fields->>'menu' = 'docs') \
             FROM tenant_domain d WHERE d.hostname = 'progetto.demo.test'",
        ))
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            (docs_links, docs_tiles),
            (10, 3),
            "the project site's manual"
        );

        for machine in [
            "sailing", "family", "kernel", "photos", "magazine", "venue", "progetto",
        ] {
            let tenant: uuid::Uuid =
                sqlx::query_scalar("SELECT tenant_id FROM tenant_domain WHERE hostname = $1")
                    .bind(format!("{machine}.demo.test"))
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(
                tenant,
                demo::tenant_id(machine),
                "{machine}: the same tenant id on every run"
            );
        }

        let across: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE NOT fields ? 'field_image'), \
               count(*) FILTER (WHERE language = 'it' \
                 AND fields->'field_body'->>'value' ~ '[Ā-ſ]'), \
               count(*) FILTER (WHERE title ~ '[Ͱ-Ͽ]'), \
               count(*) FILTER (WHERE length(title) > 80) \
             FROM item WHERE type = $1",
        )
        .bind(demo::ITEM_TYPE)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(across.0 > 0, "a post with no image");
        assert!(across.1 > 0, "an Italian post with Latin Extended A");
        assert!(across.2 > 0, "a post in a non Latin script");
        assert!(across.3 > 0, "a long title");

        let written = rows(pool).await;
        let again = demo::seed(&app.state, Demo::Themes, &assets, PASSWORD, None)
            .await
            .expect("the same demo again");
        assert!(again.already_present);
        assert_eq!(rows(pool).await, written, "a second run wrote nothing");
    });
}

/// A database holding anything the demo did not write, a user or only a
/// category tag, is refused before a row is written.
#[test]
fn the_demo_refuses_a_database_it_did_not_write() {
    run_test(async {
        for (label, write) in [
            (
                "demorefuse",
                "INSERT INTO users (id, name, pass, mail, status) \
                 VALUES (gen_random_uuid(), 'someone', 'x', 'someone@example.invalid', 1)",
            ),
            (
                "demorefusetag",
                "WITH r AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                                       created, log) \
                            VALUES ('0b11b130-0000-7000-8000-000000000002', \
                                    '0b11b130-0000-7000-8000-000000000001', \
                                    '00000000-0000-0000-0000-000000000000', 'Harbour', 1, \
                                    '{\"weight\": 0}', 0, 'seeded')) \
                 INSERT INTO item (id, current_revision_id, type, title, author_id, status, \
                                   created, changed, fields, language, item_group_id, category_id) \
                 VALUES ('0b11b130-0000-7000-8000-000000000001', \
                         '0b11b130-0000-7000-8000-000000000002', 'tag', 'Harbour', \
                         '00000000-0000-0000-0000-000000000000', 1, 0, 0, '{\"weight\": 0}', 'en', \
                         '0b11b130-0000-7000-8000-000000000001', 'tags')",
            ),
        ] {
            let (_db, _uploads, app) = app(label).await;
            sqlx::query(write).execute(&app.db).await.unwrap();
            let before = rows(&app.db).await;
            let assets = common::project_root().join("assets/demo");
            let err = demo::seed(&app.state, Demo::Themes, &assets, PASSWORD, None)
                .await
                .expect_err("a database the demo did not write was not refused");
            assert!(err.to_string().contains("did not write"), "{label}: {err}");
            assert_eq!(rows(&app.db).await, before, "{label}");
        }
    });
}
