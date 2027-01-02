#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! Performance tests: what each page costs, in exact counts (BG14).
//!
//! Each test loads one page of a generated site (see `common::perf`) as each
//! kind of visitor it has, with cold and with warm caches, and compares the
//! database statements, cache lookups, cache misses, cache writes, plugin
//! calls, host calls, gathers, renders and the statements' fingerprints with
//! `tests/fixtures/performance_counts/`. Counts, not timings, so the result
//! is the same on every machine and every run.
//!
//! A page that starts doing more (or less) work fails here until the expected
//! numbers change in the same commit. `TROVATO_BLESS_COUNTS=1` rewrites the
//! files from what the pages do now.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use common::perf::{Caches, PerfSite, Visitor, check, check_answered, expected, shared_site};
use common::run_test;

/// Held by a test that adds a comment row for a while (the measured comment
/// post, BG18), by the test that adds items for a while (the media reference
/// pages, B459) and by the test that counts the generated site's comments and
/// revisions: the tests in a target run in parallel. A lock of this process
/// alone is enough: the rows are the performance site's, on a scratch
/// database each process makes for itself, so another process (the flake
/// gate's other lane) never writes them.
///
/// Taken before the site is held alone, with `common::hold_until_cleanup`: a
/// guard dropped with the test's body is gone before its cleanups run, which then
/// deleted a type or rows the next test had just made under the same name.
static COMMENT_ROWS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const BOTH: [Caches; 2] = [Caches::Cold, Caches::Warm];

/// Visit `path` as each of `visitors`, cold and warm, check the counts, and
/// check the page is the real one: it shows every one of `shows` and none of
/// `hides`.
async fn measure(
    site: &PerfSite,
    page: &str,
    visitors: &[Visitor],
    path: &str,
    shows: &[&str],
    hides: &[&str],
) {
    for &visitor in visitors {
        for caches in BOTH {
            let visit = site.visit(page, visitor, caches, path).await;
            for wanted in shows {
                assert!(
                    visit.body.contains(wanted),
                    "{} does not show {wanted:?}",
                    visit.key
                );
            }
            for unwanted in hides {
                assert!(
                    !visit.body.contains(unwanted),
                    "{} shows {unwanted:?}",
                    visit.key
                );
            }
            check(&visit);
        }
    }
}

#[test]
fn front_page() {
    run_test(async {
        let site = shared_site();
        // The front page is the blog listing, newest first.
        measure(
            site,
            "front",
            &[Visitor::Anonymous, Visitor::User],
            "/",
            // With the site's own menu links in its navigation.
            &[&["Post 1:"][..], &common::perf::MENU_TITLES].concat(),
            &[],
        )
        .await;
    });
}

/// The front page in a second language, with a menu whose links lead to a
/// translated post, a page of the site and a page elsewhere: cold, the menu
/// costs a third statement, the one that reads the linked posts' titles in the
/// language, and warm it costs none.
///
/// Holds the site alone while the post is translated, as
/// [`page_with_media_references`] does, and the revisions
/// [`the_generated_site_is_what_was_asked_for`] counts.
#[test]
fn front_page_in_a_second_language() {
    run_test(async {
        const PLUGIN: &str = "trovato_content_translation";
        // Held until the cleanups have run, so nothing counts rows they still delete.
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let post: uuid::Uuid = sqlx::query_scalar(common::perf::LINKED_POST)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;
        // Undone below, and again when the test ends, for one that failed on the way:
        // in a turn of its own, or it would turn the plugin off in another test's visit.
        let undo = move || async move {
            sqlx::query("DELETE FROM item WHERE host_id = $1 AND kind = 8")
                .bind(post)
                .execute(&app.db)
                .await
                .unwrap();
            sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(PLUGIN)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.set_plugin_enabled(PLUGIN, false);
            app.state.clear_local_caches().await;
        };
        common::perf::defer_cleanup_alone(undo);
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled(PLUGIN).await;
        // The site has Italian: every site of these tests does.
        app.state
            .items()
            .translate(
                post,
                "it",
                "Articolo collegato",
                &serde_json::json!({}),
                &admin,
            )
            .await
            .unwrap();

        let mut visits = Vec::new();
        for caches in BOTH {
            let visit = alone.visit("front_italian", Visitor::Anonymous, caches, "/it");
            visits.push(visit.await);
        }
        undo().await;
        common::perf::settle().await;
        drop(alone);

        // The menu is drawn, its translated post at its Italian address.
        let address = format!("/it{}", common::perf::LINKED_ADDRESS);
        for visit in &visits {
            assert_eq!(visit.status, 200, "{}", visit.key);
            let body = visit.body.replace("&#x2F;", "/");
            for wanted in [&common::perf::MENU_TITLES[..], &[address.as_str()]].concat() {
                assert!(body.contains(wanted), "{}: {wanted}: {body}", visit.key);
            }
            check(visit);
        }
    });
}

/// The Dashboard as the administrator. Its panels count pending comments, so
/// it holds the comment rows still for the whole measure.
#[test]
fn admin_dashboard() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        measure(
            site,
            "admin_dashboard",
            &[Visitor::Admin],
            "/admin",
            &["href=\"/admin/content/overview\""],
            &[],
        )
        .await;
    });
}

/// The Content landing page as the administrator; it counts comments too.
#[test]
fn admin_content_landing() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        measure(
            site,
            "admin_content_landing",
            &[Visitor::Admin],
            "/admin/content/overview",
            &["href=\"/admin/content/add\""],
            &[],
        )
        .await;
    });
}

/// The People landing page as the administrator.
#[test]
fn admin_people_landing() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "admin_people_landing",
            &[Visitor::Admin],
            "/admin/people/overview",
            &["href=\"/admin/people/roles\""],
            &[],
        )
        .await;
    });
}

/// The Reports landing page as the administrator.
#[test]
fn admin_reports_landing() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "admin_reports_landing",
            &[Visitor::Admin],
            "/admin/reports/overview",
            &["href=\"/admin/reports/log\""],
            &[],
        )
        .await;
    });
}

#[test]
fn item_page_with_comments() {
    run_test(async {
        let site = shared_site();
        let path = site.item_path.clone();
        // The newest post and its three comments.
        measure(
            site,
            "item",
            &[Visitor::Anonymous, Visitor::User, Visitor::Admin],
            &path,
            &[
                "Post 1:",
                "Comment 1 on post 1.",
                "Comment 41 on post 1.",
                "Comment 81 on post 1.",
            ],
            &[],
        )
        .await;
    });
}

/// A small but real PNG: 8x8 pixels.
fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A page whose `RecordReference` field points at media items, each holding
/// an image (B459), costs the same with one reference as with ten: the
/// referenced items load in one statement (none warm) and their files in the
/// one file lookup the page makes, so neither grows with the references.
///
/// The generator makes no media, and a type with a reference field makes every
/// item page look for referrers, so the test holds the site alone while the
/// types and items exist, and removes them before it lets go. The counts are
/// checked after that, so a failed check cannot leave them behind.
#[test]
fn page_with_media_references() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let media_type = "perf_media";
        let page_type = "perf_media_page";

        let alone = site.alone().await;
        // A fallback should the setup itself fail: the explicit removal below
        // is what the other tests rely on.
        for name in [page_type, media_type] {
            app.cleanup_content_type_on_exit(name);
            let pool = app.db.clone();
            let name = name.to_string();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(&name)
                    .execute(&pool)
                    .await;
            });
        }
        let media_fields = vec![
            trovato_sdk::types::FieldDefinition::new(
                "field_file",
                trovato_sdk::types::FieldType::File,
            ),
            trovato_sdk::types::FieldDefinition::new(
                "field_alt_text",
                trovato_sdk::types::FieldType::Text { max_length: None },
            ),
        ];
        let mut reference = trovato_sdk::types::FieldDefinition::new(
            "field_media",
            trovato_sdk::types::FieldType::RecordReference(media_type.to_string()),
        );
        reference.cardinality = -1;
        for (name, fields) in [(media_type, media_fields), (page_type, vec![reference])] {
            app.state
                .content_types()
                .replace(
                    name,
                    "Media reference probe",
                    None,
                    serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
                )
                .await
                .unwrap();
        }
        let create = |item_type: &'static str, title: String, fields: serde_json::Value| {
            let admin = admin.clone();
            async move {
                app.state
                    .items()
                    .create(
                        trovato_kernel::models::CreateItem {
                            item_type: item_type.to_string(),
                            title,
                            author_id: uuid::Uuid::nil(),
                            status: Some(1),
                            promote: Some(0),
                            sticky: Some(0),
                            fields: Some(fields),
                            stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                            language: Some("en".to_string()),
                            log: None,
                        },
                        &admin,
                    )
                    .await
                    .unwrap()
                    .id
            }
        };
        let mut files = Vec::new();
        let mut media = Vec::new();
        for n in 1..=10 {
            let up = app
                .state
                .files()
                .upload(
                    uuid::Uuid::nil(),
                    &format!("perf-media-{n}.png"),
                    "image/png",
                    &small_png(),
                )
                .await
                .unwrap();
            let file_id = up.id;
            let store = app.state.files().clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = store.delete(file_id).await;
            });
            files.push(file_id);
            media.push(
                create(
                    media_type,
                    format!("Perf media {n}"),
                    serde_json::json!({
                        "field_file": file_id.to_string(),
                        "field_alt_text": format!("Perf media alt {n}"),
                    }),
                )
                .await,
            );
        }
        let one = create(
            page_type,
            "Perf page with one media".to_string(),
            serde_json::json!({ "field_media": [media[0].to_string()] }),
        )
        .await;
        let ten = create(
            page_type,
            "Perf page with ten media".to_string(),
            serde_json::json!({
                "field_media": media.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
            }),
        )
        .await;

        let mut visits = Vec::new();
        for (page, id) in [("media_refs_1", one), ("media_refs_10", ten)] {
            for caches in BOTH {
                visits.push(
                    alone
                        .visit(page, Visitor::Anonymous, caches, &format!("/item/{id}"))
                        .await,
                );
            }
        }

        // Remove everything before any other test may visit.
        for id in [one, ten].into_iter().chain(media.iter().copied()) {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        for name in [page_type, media_type] {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.content_types().invalidate(name);
        }
        for id in files {
            app.state.files().delete(id).await.unwrap();
        }
        common::perf::settle().await;
        drop(alone);

        for visit in &visits {
            assert_eq!(visit.status, 200, "{}", visit.key);
            assert!(
                visit.body.contains("Perf media alt 1"),
                "{} shows no image",
                visit.key
            );
        }
        assert!(visits[2].body.contains("Perf media alt 10"));
        assert!(visits[3].body.contains("Perf media alt 10"));
        for (with_one, with_ten) in [(&visits[0], &visits[2]), (&visits[1], &visits[3])] {
            assert_eq!(
                with_one.counts.queries, with_ten.counts.queries,
                "{} and {} must cost the same statements",
                with_one.key, with_ten.key
            );
        }
        for visit in &visits {
            check(visit);
        }
    });
}

/// A page builder page whose Card Grid names items, drawn through the card
/// lens (B540), costs the same with one reference as with ten, and as with
/// ten through three lenses that each draw the image: the items load
/// in one statement, their access is decided and their addresses read once
/// for the page, and they are planned and drawn in one batch, so nothing
/// grows with the references.
///
/// As [`page_with_media_references`], the test holds the site alone while
/// its types and items exist and removes them before it lets go.
#[test]
fn page_with_item_references() {
    run_test(async {
        let _rows = COMMENT_ROWS.lock().await;
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let post_type = "perf_ref_post";
        let page_type = "perf_ref_page";

        let alone = site.alone().await;
        for name in [page_type, post_type] {
            app.cleanup_content_type_on_exit(name);
            let pool = app.db.clone();
            let name = name.to_string();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(&name)
                    .execute(&pool)
                    .await;
            });
        }
        let post_fields = vec![
            trovato_sdk::types::FieldDefinition::new(
                "field_image",
                trovato_sdk::types::FieldType::File,
            ),
            trovato_sdk::types::FieldDefinition::new(
                "field_summary",
                trovato_sdk::types::FieldType::Text { max_length: None },
            ),
        ];
        let page_fields = vec![trovato_sdk::types::FieldDefinition::new(
            "field_layout",
            trovato_sdk::types::FieldType::PageBuilder,
        )];
        for (name, fields) in [(post_type, post_fields), (page_type, page_fields)] {
            app.state
                .content_types()
                .replace(
                    name,
                    "Item reference probe",
                    None,
                    serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
                )
                .await
                .unwrap();
        }
        let create = |item_type: &'static str, title: String, fields: serde_json::Value| {
            let admin = admin.clone();
            async move {
                app.state
                    .items()
                    .create(
                        trovato_kernel::models::CreateItem {
                            item_type: item_type.to_string(),
                            title,
                            author_id: uuid::Uuid::nil(),
                            status: Some(1),
                            promote: Some(0),
                            sticky: Some(0),
                            fields: Some(fields),
                            stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                            language: Some("en".to_string()),
                            log: None,
                        },
                        &admin,
                    )
                    .await
                    .unwrap()
                    .id
            }
        };
        let mut files = Vec::new();
        let mut posts = Vec::new();
        for n in 1..=10 {
            let up = app
                .state
                .files()
                .upload(
                    uuid::Uuid::nil(),
                    &format!("perf-ref-{n}.png"),
                    "image/png",
                    &small_png(),
                )
                .await
                .unwrap();
            let file_id = up.id;
            let store = app.state.files().clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = store.delete(file_id).await;
            });
            files.push(file_id);
            posts.push(
                create(
                    post_type,
                    format!("Perf referenced post {n}"),
                    serde_json::json!({
                        "field_image": file_id.to_string(),
                        "field_summary": format!("Perf referenced summary {n}"),
                    }),
                )
                .await,
            );
        }
        let grid = |ids: &[uuid::Uuid]| {
            serde_json::json!({ "field_layout": {
                "root": { "title": "Perf references" },
                "content": [{ "type": "CardGrid", "props": {
                    "id": "CardGrid-1",
                    "lens": "card",
                    "cards": ids.iter().map(|id| serde_json::json!({ "item": id.to_string() }))
                        .collect::<Vec<_>>(),
                } }],
            } })
        };
        let one = create(
            page_type,
            "Perf page with one reference".to_string(),
            grid(&posts[..1]),
        )
        .await;
        let ten = create(
            page_type,
            "Perf page with ten references".to_string(),
            grid(&posts),
        )
        .await;

        // The same ten through three lenses that each draw the image: still
        // one batch, so one file lookup.
        let grids: Vec<serde_json::Value> = [
            ("card", &posts[..4]),
            ("hero", &posts[4..7]),
            ("embed", &posts[7..]),
        ]
        .into_iter()
        .enumerate()
        .map(|(n, (lens, ids))| {
            serde_json::json!({ "type": "CardGrid", "props": {
                "id": format!("CardGrid-{n}"),
                "lens": lens,
                "cards": ids.iter().map(|id| serde_json::json!({ "item": id.to_string() }))
                    .collect::<Vec<_>>(),
            } })
        })
        .collect();
        let mixed = create(
            page_type,
            "Perf page with ten references through three lenses".to_string(),
            serde_json::json!({ "field_layout": {
                "root": { "title": "Perf references" },
                "content": grids,
            } }),
        )
        .await;
        let mut visits = Vec::new();
        for (page, id) in [
            ("item_refs_1", one),
            ("item_refs_10", ten),
            ("item_refs_mixed", mixed),
        ] {
            for caches in BOTH {
                visits.push(
                    alone
                        .visit(page, Visitor::Anonymous, caches, &format!("/item/{id}"))
                        .await,
                );
            }
        }

        for id in [one, ten, mixed].into_iter().chain(posts.iter().copied()) {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        for name in [page_type, post_type] {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.content_types().invalidate(name);
        }
        for id in files {
            app.state.files().delete(id).await.unwrap();
        }
        common::perf::settle().await;
        drop(alone);

        for visit in &visits {
            assert_eq!(visit.status, 200, "{}", visit.key);
            assert!(
                visit.body.contains("Perf referenced summary 1"),
                "{} draws no card",
                visit.key
            );
        }
        assert!(visits[2].body.contains("Perf referenced summary 10"));
        assert!(visits[3].body.contains("Perf referenced summary 10"));
        assert!(visits[4].body.contains("Perf referenced summary 10"));
        for (with_one, with_ten) in [
            (&visits[0], &visits[2]),
            (&visits[1], &visits[3]),
            (&visits[0], &visits[4]),
            (&visits[1], &visits[5]),
        ] {
            assert_eq!(
                with_one.counts.queries, with_ten.counts.queries,
                "{} and {} must cost the same statements",
                with_one.key, with_ten.key
            );
            assert_eq!(
                with_one.counts.plugin_calls, with_ten.counts.plugin_calls,
                "{} and {} must make the same plugin calls",
                with_one.key, with_ten.key
            );
        }
        for visit in &visits {
            check(visit);
        }
    });
}

/// Pages of live page builder blocks (B651): a page with one block its plugin
/// draws and a page with ten call that plugin once each, and cost the same
/// statements. Neither is kept by the page cache, so the warm visit calls it too.
///
/// As [`page_with_item_references`], the test holds the site alone while its
/// type and items exist and removes them before it lets go.
#[test]
fn pages_with_live_blocks() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let page_type = "perf_live_page";

        let alone = site.alone().await;
        app.cleanup_content_type_on_exit(page_type);
        let pool = app.db.clone();
        common::perf::defer_cleanup_alone(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(page_type)
                .execute(&pool)
                .await;
        });
        let field = trovato_sdk::types::FieldDefinition::new(
            "field_layout",
            trovato_sdk::types::FieldType::PageBuilder,
        );
        app.state
            .content_types()
            .replace(
                page_type,
                "Live block probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value([field]).unwrap() }),
            )
            .await
            .unwrap();
        let mut pages = Vec::new();
        for (page, count) in [("live_blocks_1", 1), ("live_blocks_10", 10)] {
            let blocks: Vec<serde_json::Value> = (1..=count)
                .map(|n| {
                    serde_json::json!({ "type": "RecentPeople", "props": {
                        "id": format!("RecentPeople-{n}"),
                        "heading": format!("Perf live block {n}"),
                    } })
                })
                .collect();
            let item = app
                .state
                .items()
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: page_type.to_string(),
                        title: format!("Perf page with {count} live blocks"),
                        author_id: uuid::Uuid::nil(),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(serde_json::json!({ "field_layout": {
                            "root": { "title": "Perf live blocks" },
                            "content": blocks,
                        } })),
                        stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin,
                )
                .await
                .unwrap();
            pages.push((page, count, item.id));
        }
        let mut visits = Vec::new();
        for (page, count, id) in &pages {
            for caches in BOTH {
                let path = format!("/item/{id}");
                let visit = alone.visit(page, Visitor::Anonymous, caches, &path).await;
                visits.push((*count, visit));
            }
        }

        for (_, _, id) in &pages {
            app.state.items().delete(*id, &admin).await.unwrap();
        }
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(page_type)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.content_types().invalidate(page_type);
        common::perf::settle().await;
        drop(alone);

        for (count, visit) in &visits {
            assert_eq!(visit.status, 200, "{}", visit.key);
            assert_eq!(
                visit.body.matches(">Perf live block ").count(),
                *count,
                "{} draws every block",
                visit.key
            );
            assert_eq!(visit.counts.plugin_calls, 1, "{} calls once", visit.key);
        }
        for (one, ten) in [(&visits[0].1, &visits[2].1), (&visits[1].1, &visits[3].1)] {
            assert_eq!(
                one.counts.queries, ten.counts.queries,
                "{} and {} must cost the same statements",
                one.key, ten.key
            );
        }
        for (_, visit) in &visits {
            check(visit);
        }
    });
}

/// Pages of `Media` fields (BG15 part 10): an item page with two of them, and a
/// listing of 5 and of 20 items with one each. Each reads all its media in one
/// statement, so the listing of 20 costs what the listing of 5 does.
///
/// Holds the site alone while the types and items exist, as
/// [`page_with_media_references`] does.
#[test]
fn pages_with_media_fields() {
    run_test(async {
        use trovato_kernel::display::store;
        use trovato_sdk::types::{FieldDefinition, FieldType};

        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let (photo_type, page_type) = ("perf_photo", "perf_album");
        let listings = [("perf_albums_5", 5_u32), ("perf_albums_20", 20)];

        let alone = site.alone().await;
        // A fallback should the setup itself fail, as in the test above.
        {
            let (pool, gather) = (app.db.clone(), app.state.gather().clone());
            common::perf::defer_cleanup_alone(move || async move {
                for name in ["perf_album", "perf_photo"] {
                    let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                        .bind(name)
                        .execute(&pool)
                        .await;
                }
                let _ = store::delete(&pool, "perf_album", "summary").await;
                for (id, _) in listings {
                    let _ = gather.delete_query(id).await;
                }
            });
        }
        for name in [page_type, photo_type] {
            app.cleanup_content_type_on_exit(name);
        }
        let mut photos = FieldDefinition::new("field_photos", FieldType::Media).label("Photos");
        photos.cardinality = -1;
        let page_fields = vec![
            FieldDefinition::new("field_lead", FieldType::Media).label("Lead"),
            photos,
        ];
        let photo_fields = vec![
            FieldDefinition::new("file", FieldType::File).label("File"),
            FieldDefinition::new("alt", FieldType::Text { max_length: None }).label("Alt"),
        ];
        for (name, kind, settings) in [
            (
                photo_type,
                "media",
                serde_json::json!({
                    "fields": photo_fields,
                    "media": { "source": "image", "source_field": "file" },
                }),
            ),
            (
                page_type,
                "content",
                serde_json::json!({ "fields": page_fields }),
            ),
        ] {
            trovato_kernel::models::ItemType::create(
                &app.db,
                trovato_kernel::models::CreateItemType {
                    type_name: name.to_string(),
                    label: name.to_string(),
                    description: None,
                    has_title: Some(true),
                    title_label: None,
                    plugin: "core".to_string(),
                    settings: Some(settings),
                    kind: kind.to_string(),
                },
            )
            .await
            .expect("create a type");
        }
        app.state.content_types().reload_from_db().await.unwrap();
        let lens = serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "title", "look": "title" },
                { "field": "field_lead", "look": "media" },
            ]
        }))
        .unwrap();
        store::save(&app.db, page_type, "summary", &lens, &page_fields)
            .await
            .unwrap()
            .expect("a lens with a media look");

        let create = |item_type: &'static str, title: String, fields: serde_json::Value| {
            let admin = admin.clone();
            async move {
                app.state
                    .items()
                    .create(
                        trovato_kernel::models::CreateItem {
                            item_type: item_type.to_string(),
                            title,
                            author_id: uuid::Uuid::nil(),
                            status: Some(1),
                            promote: Some(0),
                            sticky: Some(0),
                            fields: Some(fields),
                            stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                            language: Some("en".to_string()),
                            log: None,
                        },
                        &admin,
                    )
                    .await
                    .unwrap()
                    .id
            }
        };
        let mut files = Vec::new();
        let mut media = Vec::new();
        let mut albums = Vec::new();
        for n in 1..=20 {
            let file = app
                .state
                .files()
                .upload(
                    uuid::Uuid::nil(),
                    &format!("perf-album-{n}.png"),
                    "image/png",
                    &small_png(),
                )
                .await
                .unwrap()
                .id;
            let store = app.state.files().clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = store.delete(file).await;
            });
            files.push(file);
            let fields = serde_json::json!({
                "file": file.to_string(), "alt": format!("Perf photo {n}."),
            });
            media.push(create(photo_type, format!("Perf photo item {n}"), fields).await);
        }
        for (n, lead) in media.iter().enumerate() {
            // The first one's page shows ten more.
            let others: Vec<String> = media
                .iter()
                .skip(1)
                .take(if n == 0 { 10 } else { 0 })
                .map(ToString::to_string)
                .collect();
            let fields =
                serde_json::json!({ "field_lead": lead.to_string(), "field_photos": others });
            albums.push(create(page_type, format!("Perf album {n}"), fields).await);
        }
        for (id, rows) in listings {
            let mut listing = lens_listing(id, rows, "/unused");
            listing.definition.item_type = Some(page_type.to_string());
            listing.display.feed = None;
            app.state
                .gather()
                .register_query(listing)
                .await
                .expect("register the listing");
        }

        let mut visits = Vec::new();
        for (page, path) in [
            ("media_field_page", format!("/item/{}", albums[0])),
            ("media_field_listing_5", "/gather/perf_albums_5".to_string()),
            (
                "media_field_listing_20",
                "/gather/perf_albums_20".to_string(),
            ),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, &path).await);
            }
        }

        // Remove everything before any other test may visit.
        for (id, _) in listings {
            app.state.gather().delete_query(id).await.unwrap();
        }
        store::delete(&app.db, page_type, "summary").await.unwrap();
        for id in albums.into_iter().chain(media) {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        for name in [page_type, photo_type] {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.content_types().invalidate(name);
        }
        for id in files {
            app.state.files().delete(id).await.unwrap();
        }
        common::perf::settle().await;
        drop(alone);

        for (visit, images) in visits.iter().zip([11, 11, 5, 5, 20, 20]) {
            assert_eq!(visit.status, 200, "{}", visit.key);
            assert_eq!(
                visit.body.matches("alt=\"Perf photo ").count(),
                images,
                "{}: {}",
                visit.key,
                visit.body
            );
        }
        for (five, twenty) in [(&visits[2], &visits[4]), (&visits[3], &visits[5])] {
            assert_eq!(
                five.counts.queries, twenty.counts.queries,
                "{} and {} must cost the same statements",
                five.key, twenty.key
            );
        }
        for visit in &visits {
            check(visit);
        }
    });
}

/// The words of a page's media, files and tiles cost no statement (BG167g): they
/// are read in the statements that read those. An item page with a `Media` field,
/// a `File` field and a tile, and a gather of such items with the tile beside it,
/// each with everything translated, run in Italian what they run in English, and
/// besides only what any page in another language ran before: the lookup of the
/// address behind `/it`, on an item page the item's own words, and on a cold page
/// the titles of the items its menu links to. No count is recorded: the two
/// languages are held to each other.
///
/// Holds the site alone while it translates, as
/// [`page_with_media_references`] does.
#[test]
fn the_words_of_media_and_tiles_cost_no_statement() {
    run_test(async {
        use trovato_kernel::display::store;
        use trovato_kernel::models::tile_placement::CreatePlacement;
        use trovato_sdk::types::{FieldDefinition, FieldType};

        const PLUGIN: &str = "trovato_content_translation";
        const LISTING: &str = "perf_farms";
        /// The statement that reads an item's words in one language.
        const OWN_WORDS: &str = "select host_id as item_id, language, title";
        /// The statement that looks up the address after the language.
        const ADDRESS: &str = "from url_alias";
        /// The statement that reads the titles of the menu's linked items in one
        /// language, when the menus are not in the cache.
        const MENU_WORDS: &str = "select i.id, t.title as translated, i.title, i.kind";
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;
        // Undone below, and again when the test ends, for one that failed on the way:
        // in a turn of its own, or it would turn the plugin off in another test's visit.
        let undo = move || async move {
            let _ = app.state.gather().delete_query(LISTING).await;
            let _ = store::delete(&app.db, "perf_farm", "summary").await;
            for sql in [
                "DELETE FROM item WHERE type IN ('perf_farm', 'perf_view') \
                 OR title = 'Perf hours'",
                "DELETE FROM item_type WHERE type IN ('perf_farm', 'perf_view')",
                "DELETE FROM plugin_status WHERE name = 'trovato_content_translation'",
            ] {
                sqlx::query(sql).execute(&app.db).await.unwrap();
            }
            app.state.set_plugin_enabled(PLUGIN, false);
            app.state.content_types().reload_from_db().await.unwrap();
            app.state.clear_local_caches().await;
        };
        common::perf::defer_cleanup_alone(undo);
        for name in ["perf_farm", "perf_view"] {
            app.cleanup_content_type_on_exit(name);
        }

        common::ensure_translation_table(app);
        app.ensure_plugin_enabled(PLUGIN).await;
        // The site has Italian: every site of these tests does.
        let farm_fields = vec![
            FieldDefinition::new("field_photo", FieldType::Media).label("Photo"),
            FieldDefinition::new("field_scan", FieldType::File).label("Scan"),
        ];
        let view_fields = vec![
            FieldDefinition::new("file", FieldType::File).label("File"),
            FieldDefinition::new("alt", FieldType::Text { max_length: None }).label("Alt"),
        ];
        for (name, kind, settings) in [
            (
                "perf_view",
                "media",
                serde_json::json!({
                    "fields": view_fields,
                    "media": { "source": "image", "source_field": "file" },
                }),
            ),
            (
                "perf_farm",
                "content",
                serde_json::json!({ "fields": farm_fields }),
            ),
        ] {
            trovato_kernel::models::ItemType::create(
                &app.db,
                trovato_kernel::models::CreateItemType {
                    type_name: name.to_string(),
                    label: name.to_string(),
                    description: None,
                    has_title: Some(true),
                    title_label: None,
                    plugin: "core".to_string(),
                    settings: Some(settings),
                    kind: kind.to_string(),
                },
            )
            .await
            .expect("create a type");
        }
        app.state.content_types().reload_from_db().await.unwrap();
        let lens = serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "title", "look": "title" },
                { "field": "field_photo", "look": "media" },
                { "field": "field_scan", "look": "image" },
            ]
        }))
        .unwrap();
        store::save(&app.db, "perf_farm", "summary", &lens, &farm_fields)
            .await
            .unwrap()
            .expect("a lens with media looks");

        let items = app.state.items();
        // An item in English with its Italian words, both published.
        let create = async |item_type: &str,
                            titles: [&str; 2],
                            fields: serde_json::Value,
                            words: serde_json::Value| {
            let input = trovato_kernel::models::CreateItem {
                item_type: item_type.to_string(),
                title: titles[0].to_string(),
                author_id: uuid::Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            };
            let id = items.create(input, &admin).await.unwrap().id;
            items
                .translate(id, "it", titles[1], &words, &admin)
                .await
                .unwrap();
            id
        };
        let mut views = Vec::new();
        for (name, alts) in [
            ("photo", ["Perf photo.", "Foto perf."]),
            ("scan", ["Perf scan.", "Scansione perf."]),
        ] {
            let file = app
                .state
                .files()
                .upload(
                    uuid::Uuid::nil(),
                    &format!("perf-farm-{name}.png"),
                    "image/png",
                    &small_png(),
                )
                .await
                .unwrap()
                .id;
            let files = app.state.files().clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = files.delete(file).await;
            });
            let fields = serde_json::json!({ "file": file.to_string(), "alt": alts[0] });
            let words = serde_json::json!({ "alt": alts[1] });
            let view = create("perf_view", [name, alts[1]], fields, words).await;
            views.push((view, file));
        }
        let fields = serde_json::json!({
            "field_photo": views[0].0.to_string(), "field_scan": views[1].1.to_string(),
        });
        let farm = create(
            "perf_farm",
            ["Perf farm", "Podere perf"],
            fields,
            serde_json::json!({}),
        )
        .await;
        let body = |text: &str| {
            serde_json::json!({ "body": { "value": format!("<p>{text}</p>"),
                                          "format": "filtered_html" } })
        };
        let hours = create(
            "basic",
            ["Perf hours", "Orari perf"],
            body("Perf nine to five"),
            body("Perf dalle nove alle cinque"),
        )
        .await;
        let paths = [format!("/item/{farm}"), format!("/gather/{LISTING}")];
        app.state
            .tile_placements()
            .create(
                &admin,
                &CreatePlacement {
                    machine_name: "perf_hours".to_string(),
                    tile_id: hours,
                    theme: String::new(),
                    region: "sidebar".to_string(),
                    weight: 0,
                    active: true,
                    conditions: serde_json::json!({ "paths": paths }),
                },
            )
            .await
            .expect("place the tile");
        let mut listing = lens_listing(LISTING, 5, "/unused");
        listing.definition.item_type = Some("perf_farm".to_string());
        listing.display.feed = None;
        app.state.gather().register_query(listing).await.unwrap();

        let mut visits = Vec::new();
        for path in &paths {
            for caches in BOTH {
                let mut both = Vec::new();
                for (page, prefix) in [("in_english", ""), ("in_italian", "/it")] {
                    let path = format!("{prefix}{path}");
                    both.push(alone.visit(page, Visitor::Anonymous, caches, &path).await);
                }
                visits.push((path.clone(), both));
            }
        }
        undo().await;
        common::perf::settle().await;
        drop(alone);

        for (path, both) in &visits {
            let words = [
                [
                    "Perf farm",
                    "Perf photo.",
                    "Perf scan.",
                    "Perf nine to five",
                ],
                [
                    "Podere perf",
                    "Foto perf.",
                    "Scansione perf.",
                    "Perf dalle nove alle cinque",
                ],
            ];
            for (visit, words) in both.iter().zip(words) {
                assert_eq!(visit.status, 200, "{path} {}", visit.key);
                for word in words {
                    assert!(
                        visit.body.contains(word),
                        "{path} {}: {word}: {}",
                        visit.key,
                        visit.body
                    );
                }
            }
            let [english, italian] = [&both[0].counts, &both[1].counts];
            let more = english.mismatch(italian).unwrap_or_default();
            let times = |counts: &common::perf::Counts, part: &str| -> u32 {
                let of = counts.statements.values().filter(|s| s.sql.contains(part));
                of.map(|s| s.count).sum()
            };
            let mut known = vec![ADDRESS];
            if path.starts_with("/item/") {
                known.push(OWN_WORDS);
            }
            if both[1].key.ends_with(".cold") {
                known.push(MENU_WORDS);
            }
            for part in &known {
                assert_eq!(
                    times(italian, part),
                    times(english, part) + 1,
                    "{path} {}: {part}\n{more}",
                    both[1].key
                );
            }
            assert_eq!(
                italian.queries as usize,
                english.queries as usize + known.len(),
                "{path} {}\n{more}",
                both[1].key
            );
        }
    });
}

#[test]
fn category_page() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "category",
            &[Visitor::Anonymous, Visitor::User],
            "/blog/tag/topic-1",
            // The newest post tagged topic-1; post 1 is tagged topic-2 and
            // topic-3, so a listing that ignored the tag would show it.
            &["Post 3:"],
            &["Post 1:"],
        )
        .await;
    });
}

#[test]
fn feed() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "feed",
            // Feed readers do not sign in.
            &[Visitor::Anonymous],
            "/blog/feed.xml",
            &["<item>", "Post 1:"],
            &[],
        )
        .await;
    });
}

#[test]
fn search() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "search",
            &[Visitor::Anonymous, Visitor::User],
            "/search?q=river",
            // The one post with "river" in its title.
            &["Post 39:"],
            &[],
        )
        .await;
    });
}

#[test]
fn login_page() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "login",
            &[Visitor::Anonymous],
            "/user/login",
            &["name=\"password\""],
            &[],
        )
        .await;
    });
}

#[test]
fn admin_content_list() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "admin_content",
            &[Visitor::Admin],
            "/admin/content",
            &["Post 1:"],
            &[],
        )
        .await;
    });
}

/// The Files listing as the administrator (B246): twelve files owned by four
/// generated accounts, half of them JPEG images, so the owner lookup and the
/// image rows both show. The perf site does not enable
/// `trovato_image_styles`, so the thumbnails are off here. The rows are
/// removed again, whatever the outcome.
#[test]
fn admin_files_list() {
    run_test(async {
        // The tests that hold it add files of other owners, each one more account to read.
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let db = &site.app.db;
        let clear = || async {
            sqlx::query("DELETE FROM file_managed WHERE uri LIKE 'local://perf-files/%'")
                .execute(db)
                .await
                .unwrap();
        };
        clear().await;
        for n in 1..=12_i64 {
            let (mime, ext) = if n % 2 == 0 {
                ("image/jpeg", "jpg")
            } else {
                ("application/pdf", "pdf")
            };
            sqlx::query(
                "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, \
                 status, created, changed) \
                 VALUES (md5('perf-file:' || $1::text)::uuid, \
                         md5('1:user:' || (1 + $1 % 4)::text)::uuid, \
                         'perf-file-' || $1 || '.' || $2, \
                         'local://perf-files/perf-file-' || $1 || '.' || $2, \
                         $3, 1000 + $1, 1, 1700000000 + $1, 1700000000 + $1)",
            )
            .bind(n)
            .bind(ext)
            .bind(mime)
            .execute(db)
            .await
            .unwrap();
        }
        let outcome = tokio::spawn(async move {
            measure(
                shared_site(),
                "admin_files",
                &[Visitor::Admin],
                "/admin/content/files",
                &["perf-file-12.jpg", "perf-file-1.pdf"],
                &[],
            )
            .await;
        })
        .await;
        clear().await;
        if let Err(e) = outcome {
            std::panic::resume_unwind(e.into_panic());
        }
    });
}

/// The media library as the administrator (BG15 part 7): twelve media items
/// of one type, each with an image of its own, by four generated accounts.
/// One statement finds the page; the items, their files and their authors
/// take one more each, however many rows there are. The perf site does not
/// enable `trovato_image_styles`, so the pictures are the files themselves.
///
/// The site has no media type, and adding one empties the type caches, so the
/// test holds the site alone while the type and the items exist and removes
/// them before it lets go; the counts are checked after that.
#[test]
fn admin_media_library() {
    run_test(async {
        const MEDIA_TYPE: &str = "perf_library";
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let db = &site.app.db;
        let types = site.app.state.content_types();
        let alone = site.alone().await;
        let clear = || async {
            for sql in [
                "UPDATE item SET current_revision_id = NULL WHERE type = $1",
                "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM file_managed WHERE uri LIKE 'local://' || $1 || '/%'",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                sqlx::query(sql).bind(MEDIA_TYPE).execute(db).await.unwrap();
            }
            types.invalidate(MEDIA_TYPE);
        };
        clear().await;
        for sql in [
            "INSERT INTO item_type (type, label, plugin, kind, settings) \
             VALUES ($1, 'Perf picture', 'core', 'media', \
                     '{\"fields\": [{\"field_name\": \"file\", \"label\": \"File\", \
                                     \"field_type\": \"File\"}], \
                       \"media\": {\"source\": \"image\", \"source_field\": \"file\"}}')",
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, \
                                       status, created, changed) \
             SELECT md5($1 || ':file:' || n)::uuid, md5('1:user:' || (1 + n % 4))::uuid, \
                    n || '.jpg', 'local://' || $1 || '/' || n || '.jpg', 'image/jpeg', 1000, 1, \
                    1700000000 + n, 1700000000 + n \
             FROM generate_series(1, 12) n",
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             SELECT md5($1 || ':' || n)::uuid, $1, 'Perf picture ' || n, \
                    md5('1:user:' || (1 + n % 4))::uuid, n % 2, 1700000000 + n, 1700000000 + n, \
                    jsonb_build_object('file', md5($1 || ':file:' || n)::uuid) \
             FROM generate_series(1, 12) n",
        ] {
            sqlx::query(sql).bind(MEDIA_TYPE).execute(db).await.unwrap();
        }
        types.reload_from_db().await.unwrap();

        let mut visits = Vec::new();
        for caches in BOTH {
            visits.push(
                alone
                    .visit(
                        "admin_media",
                        Visitor::Admin,
                        caches,
                        "/admin/content/media",
                    )
                    .await,
            );
        }
        // Remove everything before any other test may visit.
        clear().await;
        common::perf::settle().await;
        drop(alone);

        for visit in &visits {
            assert_eq!(visit.status, 200, "{}", visit.key);
            for wanted in ["Perf picture 12", "Perf picture 1<", "perf_library/12.jpg"] {
                let page = visit.body.replace("&#x2F;", "/");
                assert!(page.contains(wanted), "{} shows {wanted:?}", visit.key);
            }
            check(visit);
        }
    });
}

/// The comments listing as the administrator. Another test adds a comment for
/// a while, so this holds the comment rows still for the whole measure.
#[test]
fn admin_comments_list() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        measure(
            site,
            "admin_comments",
            &[Visitor::Admin],
            "/admin/content/comments",
            &["gen_user_"],
            &[],
        )
        .await;
    });
}

/// The people listing as the administrator, sorted by name (its default).
#[test]
fn admin_people_list() {
    run_test(async {
        let site = shared_site();
        measure(
            site,
            "admin_people",
            &[Visitor::Admin],
            "/admin/people",
            &["gen_user_1"],
            &[],
        )
        .await;
    });
}

/// The harness bites: one more statement on the item page is a failure that
/// names the statement. The extra statement comes from the test router's
/// `x-perf-extra-query` probe, inside the request's profile.
#[test]
fn one_more_query_on_the_item_page_fails_its_test() {
    run_test(async {
        let site = shared_site();
        let path = site.item_path.clone();
        let visit = site
            .visit_with("item", Visitor::Anonymous, Caches::Warm, &path, true)
            .await;
        if common::perf::recording() {
            return;
        }
        let expected = expected(&visit.key).expect("item.anonymous.warm is recorded");
        let diff = expected
            .mismatch(&visit.counts)
            .expect("one more query must not match the recorded counts");
        assert_eq!(visit.counts.queries, expected.queries + 1, "{diff}");
        assert!(
            diff.contains(&format!(
                "queries: expected {}, got {}",
                expected.queries,
                expected.queries + 1
            )),
            "{diff}"
        );
        let select_one = trovato_kernel::telemetry::fingerprint::fingerprint("SELECT 1");
        assert!(
            diff.contains(&format!(
                "{select_one}: expected 0x, got 1x\n      select ?"
            )),
            "{diff}"
        );
        // And the same check the page test makes panics on it.
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&visit)));
        assert!(
            caught.is_err(),
            "check() accepted a page doing one more query"
        );
    });
}

/// A write that lets go of the site with its cache generation bump still on
/// the way does not reach the next test's warm visit (B575ai). The site
/// settings are written as the promoted front page test writes them (the
/// value they hold, so nothing else changes), and the site is let go at once:
/// the watcher's clear of the settings then emptied the view counter's cached
/// setting between the item page's warm-up and its measured request, which
/// read it again. The turn the visit takes is given only once every bump has
/// been acted on.
#[test]
fn a_settings_write_just_before_does_not_reach_a_warm_visit() {
    use trovato_kernel::models::SiteConfig;
    run_test(async {
        let site = shared_site();
        let path = site.item_path.clone();
        {
            let _alone = site.alone().await;
            let configured = SiteConfig::front_page(&site.app.db)
                .await
                .expect("read the front page")
                .unwrap_or_default();
            SiteConfig::set_front_page(&site.app.db, &configured)
                .await
                .expect("write the front page");
        }
        let visit = site
            .visit("item", Visitor::Anonymous, Caches::Warm, &path)
            .await;
        check(&visit);
    });
}

/// The generator is deterministic and does not write twice: the same options
/// on the generated site write nothing, different ones are refused, and the
/// site holds exactly what was asked for, with the ids the seed gives.
#[test]
fn the_generated_site_is_what_was_asked_for() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let db = &site.app.db;
        let options = common::perf::site_options();

        let again = trovato_kernel::generate::generate(db, &options, "unused-password-0", |_| {})
            .await
            .expect("the same options again");
        assert!(again.already_present, "the same options wrote again");

        let other = trovato_kernel::generate::GenerateOptions {
            items: options.items + 1,
            ..options.clone()
        };
        let refused = trovato_kernel::generate::generate(db, &other, "unused-password-0", |_| {})
            .await
            .expect_err("different options on a generated site were not refused");
        assert!(
            refused
                .to_string()
                .contains("already holds a generated site"),
            "{refused}"
        );

        let count = |sql: &'static str| async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(db)
                .await
                .unwrap()
        };
        assert_eq!(
            count("SELECT count(*) FROM item WHERE type = 'blog'").await,
            i64::try_from(options.items).unwrap()
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM item_revision r JOIN item i ON i.id = r.item_id \
                 WHERE i.kind NOT IN (4, 6, 7)"
            )
            .await,
            // One of each post, one of each comment, and one of each tag, which
            // is an item since BG11 part 13, beside the menu tiles' and
            // links' and the profiles, below.
            i64::try_from(options.items + options.comments + options.tags).unwrap()
        );
        assert_eq!(
            count("SELECT count(*) FROM comment").await,
            i64::try_from(options.comments).unwrap()
        );
        assert_eq!(
            count("SELECT count(*) FROM users WHERE name LIKE 'gen\\_user\\_%'").await,
            i64::try_from(options.users).unwrap()
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM item i JOIN users u ON u.id = i.author_id \
                 WHERE i.kind = 4 AND u.name LIKE 'gen\\_user\\_%' AND \
                 (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) = 1"
            )
            .await,
            // A profile each, of one version.
            i64::try_from(options.users).unwrap()
        );
        // Ids come from the seed and the row number.
        assert_eq!(
            count("SELECT count(*) FROM item WHERE id = md5('1:item:40')::uuid").await,
            1
        );
        // The comment count each post carries matches its comments.
        assert_eq!(
            count(
                "SELECT count(*) FROM item i WHERE i.kind <> 1 AND \
                 COALESCE((SELECT a.value FROM item_aggregate a WHERE a.name = 'comments' \
                 AND a.key = i.id::text AND a.scope = 'all'), 0) <> \
                 (SELECT count(*) FROM comment c WHERE c.item_id = i.id)"
            )
            .await,
            0
        );

        // Every generated row is what the seed gives, not just its id: a
        // digest of the posts, their revisions and the comments, against the
        // one recorded when the generator was written. (A profile is made
        // by the database with its account, its id drawn then.)
        let digest = |sql: &'static str| async move {
            sqlx::query_scalar::<_, String>(sql)
                .fetch_one(db)
                .await
                .unwrap()
        };
        assert_eq!(
            digest(
                "SELECT md5(string_agg(concat_ws('|', id, current_revision_id, title, author_id, \
                 status, created, changed, fields, (SELECT count(*) FROM comment c \
                 WHERE c.item_id = item.id)), ',' ORDER BY id)) \
                 FROM item WHERE type = 'blog'"
            )
            .await,
            ITEM_DIGEST
        );
        assert_eq!(
            digest(
                "SELECT md5(string_agg(concat_ws('|', id, item_id, author_id, title, fields, \
                 created), ',' ORDER BY id)) FROM item_revision \
                 WHERE item_id IN (SELECT id FROM item WHERE kind NOT IN (1, 2, 4, 6, 7))"
            )
            .await,
            REVISION_DIGEST,
            "the posts' revisions (a tag's, BG11 part 13, is counted above)"
        );
        assert_eq!(
            digest(
                "SELECT md5(string_agg(concat_ws('|', id, item_id, author_id, body, status, \
                 created, depth), ',' ORDER BY id)) FROM comment"
            )
            .await,
            COMMENT_DIGEST
        );
    });
}

/// What `site_options()` generates, as digests of the rows (see above). A
/// change to the generator's output changes these in the same commit.
const ITEM_DIGEST: &str = "8cce5aec48e03bb29cf0e599ca71506a";
const REVISION_DIGEST: &str = "520f7c8627fd8bf298b2b9ba47d780a0";
const COMMENT_DIGEST: &str = "e6ec1a320125e00c01e046c88cd65dd6";

/// A database with anything in it the generator did not write is refused
/// before a row is written: a real site is never generated into.
#[test]
fn generate_refuses_a_database_it_did_not_generate() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("genrefuse").await;
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status) \
             VALUES (gen_random_uuid(), 'someone', 'x', 'someone@example.invalid', 1)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let err = trovato_kernel::generate::generate(
            db.pool(),
            &common::perf::site_options(),
            "perf-refuse-password-0",
            |_| {},
        )
        .await
        .expect_err("a database with a user in it was not refused");
        assert!(err.to_string().contains("did not write"), "{err}");
        let written: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM users WHERE name LIKE 'gen\\_%') \
             + (SELECT count(*) FROM category_tag_rows WHERE slug LIKE 'topic-%')",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(written, 0);
    });
}

/// Every account the generator writes records when its password was set,
/// as any other new account does, so a maximum age switched on later counts
/// from that time.
#[test]
fn generated_accounts_record_when_their_password_was_set() {
    run_test(async {
        let site = shared_site();
        let missing: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM users WHERE name LIKE 'gen\\_%' AND pass_changed IS NULL",
        )
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        assert_eq!(missing, 0, "generated accounts with no pass_changed");
    });
}

/// Every account the generator writes, the administrator too, has exactly one
/// `account.created` event, shaped as the other creation paths shape theirs:
/// `path` `generate`, `by` `operator`, no actor, no address, a v7 id, and
/// `admin` on the administrator's alone.
#[test]
fn generate_records_every_account_it_creates() {
    run_test(async {
        let site = shared_site();
        let db = &site.app.db;
        let options = common::perf::site_options();

        let accounts: Vec<(uuid::Uuid, String, bool)> = sqlx::query_as(
            "SELECT id, name, EXISTS (SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id \
             WHERE ur.user_id = users.id AND r.is_admin) FROM users \
             WHERE name LIKE 'gen\\_%' ORDER BY name",
        )
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(accounts.len(), usize::try_from(options.users).unwrap() + 1);

        // Every `account.created` a generated account has, whatever its path
        // or shape: a second event of any kind is as wrong as none.
        type Event = (
            uuid::Uuid,
            Option<uuid::Uuid>,
            String,
            Option<uuid::Uuid>,
            Option<String>,
            Option<String>,
            Option<String>,
            serde_json::Value,
        );
        let events: Vec<Event> = sqlx::query_as(
            "SELECT e.id, e.user_id, e.outcome, e.actor_id, e.subject_hash, e.ip_address, \
                    e.user_agent, e.details \
             FROM security_audit_log e JOIN users u ON u.id = e.user_id \
             WHERE e.kind = 'account.created' AND u.name LIKE 'gen\\_%'",
        )
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(
            events.len(),
            accounts.len(),
            "one event per generated account"
        );
        // And no `generate` event for an account that is not a generated one.
        let generate_events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM security_audit_log \
             WHERE kind = 'account.created' AND details->>'path' = 'generate'",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(generate_events, i64::try_from(accounts.len()).unwrap());

        for (id, name, is_admin) in &accounts {
            let mine: Vec<_> = events.iter().filter(|e| e.1 == Some(*id)).collect();
            assert_eq!(mine.len(), 1, "{name} has {} events", mine.len());
            let (event_id, _, outcome, actor, subject, ip, agent, details) = mine[0];
            assert_eq!(event_id.get_version_num(), 7, "{name}'s event id");
            assert_eq!(outcome, "success", "{name}");
            assert_eq!(
                (actor, subject, ip, agent),
                (&None, &None, &None, &None),
                "{name}: an actor, a subject, an address or a user agent"
            );
            assert_eq!(details["path"], "generate", "{name}: {details}");
            assert_eq!(details["by"], "operator", "{name}: {details}");
            assert_eq!(details["active"], true, "{name}: {details}");
            if *is_admin {
                assert_eq!(name, "gen_admin");
                assert_eq!(details["admin"], true, "{name}: {details}");
            } else {
                assert!(details.get("admin").is_none(), "{name}: {details}");
            }
        }
    });
}

/// Signing up writes the account and queues its verification mail in one
/// transaction (BG18): the queue adds one insert to the write, and the counts
/// say so.
#[test]
fn signup() {
    run_test(async {
        // Registration was opened when the site was built (crates/kernel-test-common/src/perf.rs).
        let site = shared_site();
        let name = format!("perf_{}", uuid::Uuid::now_v7().simple());
        let mail = format!("{name}@perf.example.test");
        let visit = site
            .submit(
                "signup",
                Visitor::Anonymous,
                "/user/register/json",
                serde_json::json!({
                    "username": name,
                    "mail": mail,
                    "password": "Perf-Password-123",
                }),
            )
            .await;
        assert_eq!(visit.status, 200, "{}", visit.body);
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mail_outbox
             WHERE recipient = $1 AND category = 'registration_verify'",
        )
        .bind(&mail)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        assert_eq!(queued, 1, "the measured request queued the verification");
        check(&visit);
    });
}

/// Posting a visible comment on someone else's post queues the author's
/// notification in the comment's own transaction (BG18).
#[test]
fn comment() {
    run_test(async {
        // Its comment exists between the measured post and the delete below;
        // the generated-site check counts every comment, so it waits.
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        // The second newest post: the item page test measures the newest, and
        // must not find a fourth comment on it.
        let item: uuid::Uuid = sqlx::query_scalar("SELECT md5('1:item:2')::uuid")
            .fetch_one(&site.app.db)
            .await
            .unwrap();
        let visit = site
            .submit(
                "comment",
                Visitor::Admin,
                &format!("/api/v1/item/{item}/comments"),
                serde_json::json!({ "body": "A measured comment" }),
            )
            .await;
        assert_eq!(visit.status, 200, "{}", visit.body);
        let comment: serde_json::Value = serde_json::from_str(&visit.body).unwrap();
        let queued: i64 =
            sqlx::query_scalar("SELECT count(*) FROM mail_outbox WHERE dedupe_key = $1")
                .bind(format!(
                    "comment-published:{}",
                    comment["id"].as_str().unwrap()
                ))
                .fetch_one(&site.app.db)
                .await
                .unwrap();
        assert_eq!(queued, 1, "the measured request queued the notification");
        // The generated site is counted by another test: leave it as it was.
        // The delete drops the site's cached items, so it holds the site: the
        // turn `submit` took is over, and another test may be mid visit.
        let alone = site.alone().await;
        site.app
            .state
            .comments()
            .delete(
                comment["id"].as_str().unwrap().parse().unwrap(),
                &trovato_kernel::tap::UserContext::administrator(uuid::Uuid::nil(), Vec::new()),
            )
            .await
            .unwrap();
        drop(alone);
        check(&visit);
    });
}

// ── Writes the security log records (B277) ─────────────────────────────────
//
// Each of these writes an account change and the security event that records
// it, in one transaction. The counts pin what that costs; the ignored
// `security_event_write_latency` below times the same requests.

/// The password every account made by these tests starts with, and the one
/// the password change alternates with.
const WRITE_PASSWORDS: [&str; 2] = ["Perf-Write-Password-1", "Perf-Write-Password-2"];

/// A signed-in member of the site of its own: `(id, name, cookies)`.
async fn own_member(site: &PerfSite, prefix: &str) -> (uuid::Uuid, String, String) {
    site.member(prefix, WRITE_PASSWORDS[0]).await
}

/// The `content` of the page's `csrf-token` meta tag, or nothing when it has
/// none (an anonymous page served from the page cache), as
/// [`PerfSite::submit`] reads it.
fn meta_csrf(html: &str) -> String {
    let marker = "name=\"csrf-token\" content=\"";
    html.find(marker)
        .and_then(|start| html[start + marker.len()..].split('"').next())
        .unwrap_or_default()
        .to_string()
}

/// Self registration, as the registration form at `/user/register` posts it.
fn register(html: &str, name: &str) -> axum::http::Request<axum::body::Body> {
    let fields = common::form_fields(html, "user_register");
    let password = WRITE_PASSWORDS[0];
    axum::http::Request::post("/user/register")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(format!(
            "{fields}&username={name}&mail={}&password={password}&confirm_password={password}",
            urlencoding::encode(&format!("{name}@perf.example.test")),
        )))
        .unwrap()
}

/// The profile page's password change, from `from` to `to`.
fn change_password(html: &str, from: &str, to: &str) -> axum::http::Request<axum::body::Body> {
    let fields = common::form_fields(html, "user_password_change");
    axum::http::Request::post("/user/password")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(format!(
            "{fields}&current_password={from}&new_password={to}&confirm_password={to}"
        )))
        .unwrap()
}

/// The administrator's edit form for the account `name`, saved with `mail`.
fn admin_edit(
    html: &str,
    id: uuid::Uuid,
    name: &str,
    mail: &str,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::post(format!("/admin/people/{id}/edit"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(format!(
            "{}&name={}&mail={}&status=1",
            common::form_fields(html, "user_form"),
            urlencoding::encode(name),
            urlencoding::encode(mail),
        )))
        .unwrap()
}

/// `POST /api/v1/tokens`, as the tokens page sends it.
fn create_token(html: &str) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::post("/api/v1/tokens")
        .header("content-type", "application/json")
        .header("x-csrf-token", meta_csrf(html))
        .body(axum::body::Body::from(
            serde_json::json!({ "name": "perf", "scopes": ["content:read"], "expires_in_days": 30 }).to_string(),
        ))
        .unwrap()
}

/// Self registration through the form: the account, its verification mail
/// and `account.created` commit together.
#[test]
fn registration_form() {
    run_test(async {
        // Registration was opened when the site was built (crates/kernel-test-common/src/perf.rs).
        let site = shared_site();
        let name = format!("perf_form_{}", uuid::Uuid::now_v7().simple());
        let written = site
            .write(
                "registration_form.anonymous.post",
                "",
                "/user/register",
                true,
                |html| register(html, &name),
            )
            .await;
        let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&site.app.db)
            .await
            .unwrap_or_else(|e| panic!("the form made no account ({e}): {}", written.visit.body));
        assert_eq!(events_of(site, "account.created", id).await, 1);
        check_answered(&written.visit, 200);
    });
}

/// How many security events of `kind` name `user_id`.
async fn events_of(site: &PerfSite, kind: &str, user_id: uuid::Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM security_audit_log WHERE kind = $1 AND user_id = $2")
        .bind(kind)
        .bind(user_id)
        .fetch_one(&site.app.db)
        .await
        .unwrap()
}

/// A member changing their own password writes the hash and
/// `password.changed`, and commits them together.
#[test]
fn password_change() {
    run_test(async {
        let site = shared_site();
        let (id, _, cookies) = own_member(site, "perf_pw").await;
        let written = site
            .write(
                "password_change.user.post",
                &cookies,
                "/user/profile",
                true,
                |html| change_password(html, WRITE_PASSWORDS[0], WRITE_PASSWORDS[1]),
            )
            .await;
        assert_eq!(events_of(site, "password.changed", id).await, 1);
        check(&written.visit);
    });
}

/// An administrator changing an account's e-mail address writes the account
/// and `user.mail_changed`, and commits them together.
#[test]
fn admin_user_edit() {
    run_test(async {
        let site = shared_site();
        let (id, name, _) = own_member(site, "perf_edit").await;
        let admin = site.cookies_of(Visitor::Admin).to_string();
        let page = format!("/admin/people/{id}/edit");
        let written = site
            .write("admin_user_edit.admin.post", &admin, &page, true, |html| {
                admin_edit(html, id, &name, &format!("{name}@changed.example.test"))
            })
            .await;
        assert_eq!(events_of(site, "user.mail_changed", id).await, 1);
        check_answered(&written.visit, 303);
    });
}

/// Issuing an API token writes the token and `api_token.created`, and
/// commits them together.
#[test]
fn api_token_create() {
    run_test(async {
        let site = shared_site();
        let (id, _, cookies) = own_member(site, "perf_token").await;
        let written = site
            .write(
                "api_token_create.user.post",
                &cookies,
                "/user/tokens",
                true,
                create_token,
            )
            .await;
        assert_eq!(events_of(site, "api_token.created", id).await, 1);
        check_answered(&written.visit, 201);
    });
}

/// The `q`th quantile of `samples` (sorted here), nearest rank.
fn quantile(samples: &mut [std::time::Duration], q: f64) -> std::time::Duration {
    samples.sort_unstable();
    let rank = (q * samples.len() as f64).ceil() as usize;
    samples[rank.clamp(1, samples.len()) - 1]
}

/// What every timed write of one path must leave behind: one event of
/// `kind`, naming `user` when there is one and carrying `path` as its
/// `details.path` when that is set, per request.
struct Expect<'a> {
    kind: &'a str,
    user: Option<uuid::Uuid>,
    path: Option<&'a str>,
}

/// How many events `expect` describes were written at or after `since`
/// (Unix seconds, as `security_audit_log.created` holds it).
async fn written_since(site: &PerfSite, expect: &Expect<'_>, since: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM security_audit_log WHERE kind = $1 AND created >= $2 \
         AND ($3::uuid IS NULL OR user_id = $3) \
         AND ($4::text IS NULL OR details->>'path' = $4)",
    )
    .bind(expect.kind)
    .bind(since)
    .bind(expect.user)
    .bind(expect.path)
    .fetch_one(&site.app.db)
    .await
    .unwrap()
}

/// Time `runs` writes after `warmup` unmeasured ones, and print the median
/// and 95th percentile latency and the statements per request.
///
/// A request that answered but changed nothing (a form shown again with an
/// error, a redirect to the sign in page) must not be timed as a write: once
/// the runs are done, outside the timed requests, every one of them must have
/// written its event, or the timing is refused.
async fn time_write<F, Fut>(
    site: &PerfSite,
    label: &str,
    expect: Expect<'_>,
    warmup: usize,
    runs: usize,
    mut one: F,
) where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = common::perf::Written>,
{
    let since: i64 =
        sqlx::query_scalar("SELECT floor(EXTRACT(EPOCH FROM clock_timestamp()))::bigint")
            .fetch_one(&site.app.db)
            .await
            .unwrap();
    let mut samples = Vec::with_capacity(runs);
    let mut statements = std::collections::BTreeMap::<u32, usize>::new();
    for i in 0..warmup + runs {
        let written = one(i).await;
        assert!(
            (200..400).contains(&written.visit.status),
            "{label} answered {}: {}",
            written.visit.status,
            written.visit.body
        );
        if i >= warmup {
            samples.push(written.elapsed);
            *statements.entry(written.visit.counts.queries).or_default() += 1;
        }
    }
    let written = written_since(site, &expect, since).await;
    assert_eq!(
        written,
        (warmup + runs) as i64,
        "{label}: {} requests wrote {written} {} events",
        warmup + runs,
        expect.kind
    );
    let p50 = quantile(&mut samples, 0.50);
    let p95 = quantile(&mut samples, 0.95);
    println!(
        "B277 {label}: p50 {:.3} ms, p95 {:.3} ms, statements per request {statements:?} ({runs} runs after {warmup} warmup)",
        p50.as_secs_f64() * 1000.0,
        p95.as_secs_f64() * 1000.0,
    );
}

/// The latency of the four writes above, on a warm site: 200 requests each
/// after 20 unmeasured ones. Timings differ by machine, so this is not run
/// with the suite; run it on a release build with nothing else running:
///
/// ```sh
/// cargo test --release -p trovato-kernel --test performance_test \
///     security_event_write_latency -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a timing, not a check: run by hand on a quiet machine"]
fn security_event_write_latency() {
    run_test(async {
        const WARMUP: usize = 20;
        const RUNS: usize = 200;
        let site = shared_site();

        let registration = Expect {
            kind: "account.created",
            user: None,
            path: Some("registration"),
        };
        time_write(
            site,
            "registration",
            registration,
            WARMUP,
            RUNS,
            |_| async {
                let name = format!("perf_reg_{}", uuid::Uuid::now_v7().simple());
                site.write("bench", "", "/user/register", false, |html| {
                    register(html, &name)
                })
                .await
            },
        )
        .await;

        let (pw_id, _, pw_cookies) = own_member(site, "perf_pw_bench").await;
        let cookies = std::sync::Mutex::new(pw_cookies);
        let changed = Expect {
            kind: "password.changed",
            user: Some(pw_id),
            path: None,
        };
        time_write(site, "password change", changed, WARMUP, RUNS, |i| {
            let cookies = &cookies;
            async move {
                site.app
                    .state
                    .rate_limiter()
                    .reset("password", &pw_id.to_string())
                    .await
                    .ok();
                let (from, to) = (WRITE_PASSWORDS[i % 2], WRITE_PASSWORDS[(i + 1) % 2]);
                let current = cookies.lock().unwrap().clone();
                let written = site
                    .write("bench", &current, "/user/profile", false, |html| {
                        change_password(html, from, to)
                    })
                    .await;
                *cookies.lock().unwrap() = written.cookies.clone();
                written
            }
        })
        .await;

        let (edit_id, edit_name, _) = own_member(site, "perf_edit_bench").await;
        let admin = site.cookies_of(Visitor::Admin).to_string();
        let edit_page = format!("/admin/people/{edit_id}/edit");
        let edited = Expect {
            kind: "user.mail_changed",
            user: Some(edit_id),
            path: None,
        };
        time_write(site, "admin user edit", edited, WARMUP, RUNS, |i| {
            let (admin, edit_page, edit_name) = (&admin, &edit_page, &edit_name);
            async move {
                let mail = format!("{edit_name}+{}@perf.example.test", i % 2);
                site.write("bench", admin, edit_page, false, |html| {
                    admin_edit(html, edit_id, edit_name, &mail)
                })
                .await
            }
        })
        .await;

        let (token_id, _, token_cookies) = own_member(site, "perf_token_bench").await;
        let issued = Expect {
            kind: "api_token.created",
            user: Some(token_id),
            path: None,
        };
        time_write(site, "api token create", issued, WARMUP, RUNS, |_| {
            let token_cookies = &token_cookies;
            async move {
                // Under the per-account limit, whatever the run before left.
                sqlx::query("DELETE FROM api_tokens WHERE user_id = $1")
                    .bind(token_id)
                    .execute(&site.app.db)
                    .await
                    .unwrap();
                site.write("bench", token_cookies, "/user/tokens", false, create_token)
                    .await
            }
        })
        .await;
    });
}

/// A gather of the blog's posts, `items` a page, served at
/// `/gather/<id>` and with a feed of `items` entries at `feed`.
fn lens_listing(query_id: &str, items: u32, feed: &str) -> trovato_kernel::gather::GatherQuery {
    use trovato_kernel::gather::{
        DisplayFormat, GatherQuery, QueryDefinition, QueryDisplay, QuerySort, SortDirection,
    };
    GatherQuery {
        query_id: query_id.to_string(),
        label: "Lens listing".to_string(),
        description: None,
        definition: QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            filters: vec![
                serde_json::from_value(serde_json::json!({
                    "field": "status", "operator": "equals", "value": 1,
                    "exposed": false, "exposed_label": null,
                }))
                .expect("status filter"),
            ],
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "created".to_string(),
                direction: SortDirection::Desc,
                nulls: None,
            }],
            ..Default::default()
        },
        display: QueryDisplay {
            format: DisplayFormat::List,
            items_per_page: Some(items),
            feed: Some(
                serde_json::from_value(serde_json::json!({
                    "path": feed,
                    "title": "Lens feed",
                    "items": items,
                    "full_content": true,
                }))
                .expect("feed config"),
            ),
            ..Default::default()
        },
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

/// Teasers drawn through lenses cost the same whatever the number of rows
/// (B478d): a listing and a feed of 20 posts run the same statements, the
/// same number of times, as the same listing and feed of 5. Every row's
/// files, references, terms and aliases are loaded in one batch.
#[test]
fn a_lens_listing_costs_the_same_at_5_and_20_rows() {
    run_test(async {
        let site = shared_site();
        let app = &site.app;
        let alone = site.alone().await;
        let queries = [
            lens_listing("perf_lens_5", 5, "/perf-lens/5.xml"),
            lens_listing("perf_lens_20", 20, "/perf-lens/20.xml"),
        ];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the listing");
        }
        let mut visits = Vec::new();
        for (page, path) in [
            ("lens_listing_5", "/gather/perf_lens_5"),
            ("lens_listing_20", "/gather/perf_lens_20"),
            ("lens_feed_5", "/perf-lens/5.xml"),
            ("lens_feed_20", "/perf-lens/20.xml"),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, path).await);
            }
        }
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the listing");
        }
        drop(alone);

        let rows = |visit: &common::perf::Visit, marker: &str| visit.body.matches(marker).count();
        // listing 5 cold, warm; listing 20 cold, warm; feed 5 cold, warm; feed 20 cold, warm.
        for (i, visit) in visits.iter().enumerate() {
            let (marker, want) = if i < 4 {
                (
                    "<article class=\"lens lens--summary",
                    if i < 2 { 5 } else { 20 },
                )
            } else {
                ("<item>", if i < 6 { 5 } else { 20 })
            };
            assert_eq!(rows(visit, marker), want, "{}: {}", visit.key, visit.body);
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3), (4, 6), (5, 7)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// A spread over the blog's posts, `items` a page: `grid` through the
/// `card` lens, or `table` over the title, author and created columns.
fn spread_listing(query_id: &str, items: u32, spread: &str) -> trovato_kernel::gather::GatherQuery {
    let mut query = lens_listing(query_id, items, &format!("/perf-spread/{query_id}.xml"));
    query.display.feed = None;
    query.display.layout = serde_json::from_value(match spread {
        "grid" | "photo_grid" => serde_json::json!({
            "spread": { "name": "grid", "settings": { "columns": { "base": 1, "md": 2, "lg": 4 } } },
            "row": { "lens": "card" },
        }),
        "carousel" => serde_json::json!({
            "spread": { "name": "carousel", "settings": {
                "per_view": { "base": 1, "md": 2, "lg": 3 }, "dots": true, "autoplay": true,
            } },
            "row": { "lens": "card" },
        }),
        "ribbon" => serde_json::json!({
            "spread": { "name": "ribbon", "settings": { "separator": "slash", "show_count": true } },
            "row": { "lens": "card" },
        }),
        "gallery" => serde_json::json!({
            "spread": { "name": "gallery", "settings": {
                "image_field": "field_image", "caption_field": "title",
            } },
            "row": { "lens": "card" },
        }),
        _ => serde_json::json!({
            "spread": { "name": "table", "settings": { "caption": "Posts" } },
            "row": { "fields": [
                { "field": "title", "label": "Title" },
                { "field": "created", "look": "date", "label": "Posted" },
            ] },
            "exposed_sorts": [{ "field": "created", "label": "Posted" }],
        }),
    })
    .expect("spread layout");
    if spread == "gallery" || spread == "photo_grid" {
        query.definition.item_type = Some(PHOTO_TYPE.to_string());
    }
    query
}

/// The content type a gallery is measured over: one image per item.
const PHOTO_TYPE: &str = "perf_photo";

/// A spread draws its rows at one cost whatever their number (B478e): a grid
/// of 20 posts through `card` and a table of 20 run the same statements, the
/// same number of times, with no more plugin calls, as the same grid and
/// table of 5. No row calls a plugin.
#[test]
fn a_grid_and_a_table_cost_the_same_at_5_and_20_rows() {
    run_test(async {
        let site = shared_site();
        let app = &site.app;
        let alone = site.alone().await;
        let queries = [
            spread_listing("perf_grid_5", 5, "grid"),
            spread_listing("perf_grid_20", 20, "grid"),
            spread_listing("perf_table_5", 5, "table"),
            spread_listing("perf_table_20", 20, "table"),
        ];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the spread");
        }
        let mut visits = Vec::new();
        for (page, path) in [
            ("spread_grid_5", "/gather/perf_grid_5"),
            ("spread_grid_20", "/gather/perf_grid_20"),
            ("spread_table_5", "/gather/perf_table_5"),
            ("spread_table_20", "/gather/perf_table_20"),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, path).await);
            }
        }
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the spread");
        }
        drop(alone);

        // grid 5 cold, warm; grid 20 cold, warm; table 5 cold, warm; table 20 cold, warm.
        for (i, visit) in visits.iter().enumerate() {
            let (marker, want) = if i < 4 {
                ("class=\"spread-grid__cell\"", if i < 2 { 5 } else { 20 })
            } else {
                ("<td data-label=\"Title\"", if i < 6 { 5 } else { 20 })
            };
            assert_eq!(
                visit.body.matches(marker).count(),
                want,
                "{}: {}",
                visit.key,
                visit.body
            );
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3), (4, 6), (5, 7)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// The interactive spreads draw their rows at one cost whatever their
/// number (B478f): a carousel of 20 posts through `card` and a gallery of 20
/// photos, each with its image, run the same statements, the same number of
/// times, with no more plugin calls, as the same carousel and gallery of 5.
/// A carousel's slides and a gallery's labels and thumbnails are read from
/// the gather's own rows (their files resolved by the gather in one batch);
/// no row calls a plugin.
///
/// The generator makes no images, so the test makes a photo type and 20
/// photos, each with an uploaded image, while it holds the site alone, and
/// removes them before it lets go. The counts are checked after that, so a
/// failed check cannot leave them behind.
#[test]
fn a_carousel_and_a_gallery_cost_the_same_at_5_and_20_rows() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;

        // A fallback should the setup itself fail: the explicit removal
        // below is what the other tests rely on.
        app.cleanup_content_type_on_exit(PHOTO_TYPE);
        {
            let pool = app.db.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(PHOTO_TYPE)
                    .execute(&pool)
                    .await;
            });
        }
        let fields = vec![trovato_sdk::types::FieldDefinition::new(
            "field_image",
            trovato_sdk::types::FieldType::File,
        )];
        app.state
            .content_types()
            .replace(
                PHOTO_TYPE,
                "Gallery photo probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
            )
            .await
            .unwrap();
        let mut files = Vec::new();
        let mut photos = Vec::new();
        for n in 1..=20 {
            let up = app
                .state
                .files()
                .upload(
                    uuid::Uuid::nil(),
                    &format!("perf-photo-{n}.png"),
                    "image/png",
                    &small_png(),
                )
                .await
                .unwrap();
            let file_id = up.id;
            let store = app.state.files().clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = store.delete(file_id).await;
            });
            files.push(file_id);
            let id = app
                .state
                .items()
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: PHOTO_TYPE.to_string(),
                        title: format!("Perf photo {n}"),
                        author_id: uuid::Uuid::nil(),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(serde_json::json!({ "field_image": file_id.to_string() })),
                        stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin,
                )
                .await
                .unwrap()
                .id;
            photos.push(id);
        }

        let queries = [
            spread_listing("perf_carousel_5", 5, "carousel"),
            spread_listing("perf_carousel_20", 20, "carousel"),
            spread_listing("perf_gallery_5", 5, "gallery"),
            spread_listing("perf_gallery_20", 20, "gallery"),
            spread_listing("perf_photo_grid_5", 5, "photo_grid"),
            spread_listing("perf_photo_grid_20", 20, "photo_grid"),
        ];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the spread");
        }
        let mut visits = Vec::new();
        for (page, path) in [
            ("spread_carousel_5", "/gather/perf_carousel_5"),
            ("spread_carousel_20", "/gather/perf_carousel_20"),
            ("spread_gallery_5", "/gather/perf_gallery_5"),
            ("spread_gallery_20", "/gather/perf_gallery_20"),
            ("spread_photo_grid_5", "/gather/perf_photo_grid_5"),
            ("spread_photo_grid_20", "/gather/perf_photo_grid_20"),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, path).await);
            }
        }

        // Remove everything before any other test may visit.
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the spread");
        }
        for id in photos {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(PHOTO_TYPE)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.content_types().invalidate(PHOTO_TYPE);
        for id in files {
            app.state.files().delete(id).await.unwrap();
        }
        common::perf::settle().await;
        drop(alone);

        // carousel 5 cold, warm; carousel 20 cold, warm; gallery 5 cold, warm;
        // gallery 20 cold, warm; photo grid 5 cold, warm; photo grid 20 cold, warm.
        for (i, visit) in visits.iter().enumerate() {
            let want = if i % 4 < 2 { 5 } else { 20 };
            // A carousel's slides; a gallery's thumbnails, each a link to
            // its own image (a row without one would be a text cell); a
            // grid's cards, each with its image (B478h).
            let markers: &[&str] = if i < 4 {
                &["class=\"spread-carousel__slide\""]
            } else if i < 8 {
                &["class=\"spread-gallery__cell\"", "data-lightbox-item"]
            } else {
                &["class=\"spread-grid__cell\"", "class=\"look-image\""]
            };
            // The grid is its page's first spread: its first image is eager and
            // fetched first, every other lazy. The perf site does not enable
            // `trovato_image_styles`, so each is the original file; the
            // picture path (`image_set::picture`) adds no statement, being
            // synchronous code over the in memory registry, and
            // `image_sets_test` checks its markup.
            if i >= 8 {
                assert_eq!(
                    visit
                        .body
                        .matches("loading=\"eager\" fetchpriority=\"high\"")
                        .count(),
                    1,
                    "{}: {}",
                    visit.key,
                    visit.body
                );
                assert_eq!(
                    visit
                        .body
                        .matches("loading=\"lazy\" decoding=\"async\"")
                        .count(),
                    want - 1,
                    "{}",
                    visit.key
                );
            }
            for marker in markers {
                assert_eq!(
                    visit.body.matches(marker).count(),
                    want,
                    "{} {marker}: {}",
                    visit.key,
                    visit.body
                );
            }
            // Drawing the rows calls no plugin (B478i pins it absolutely).
            assert_eq!(
                visit.counts.plugin_calls, 0,
                "{} called a plugin",
                visit.key
            );
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3), (4, 6), (5, 7), (8, 10), (9, 11)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// The content type the deep references are measured over: each item
/// references the next, and a category term three deep.
const CHAIN_TYPE: &str = "perf_chain";

/// The category the chain's term is in: a trail of three terms.
const CHAIN_TOPICS: &str = "perf_chain_topics";

/// A spread a plugin adds draws at the cost of a kernel one, and nested
/// references cost one batch per depth (B478i, `docs/design/display.md`,
/// section 7). The example plugin's `ribbon` through `card`, at 5 and 20
/// posts, and a `list` of items each drawing the item it references through
/// `compact`, which draws the next the same way, to the depth limit of 3:
/// every one of those items also drawing its category term three deep as a
/// trail (`category_trail`), so the rows reference items and categories;
/// each page is pinned in absolute counts, 20 rows run the same statements
/// the same number of times as 5, and no page calls a plugin. The ribbon's
/// template is the plugin's, linted at load and its output cleaned at
/// render; neither is a plugin call.
///
/// A type with a reference field makes every item page look for referrers,
/// so the test holds the site alone while the chain exists and removes it
/// before it lets go. The counts are checked after that.
#[test]
fn a_plugin_spread_and_deep_references_cost_the_same_at_5_and_20_rows() {
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;

        // Fallbacks should the setup itself fail: the explicit removal below
        // is what the other tests rely on.
        app.cleanup_content_type_on_exit(CHAIN_TYPE);
        {
            let pool = app.db.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE category_id = $1")
                    .bind(CHAIN_TOPICS)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                    .bind(CHAIN_TOPICS)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(CHAIN_TYPE)
                    .execute(&pool)
                    .await;
                let _ = trovato_kernel::display::store::delete(&pool, CHAIN_TYPE, "compact").await;
            });
        }
        let next = trovato_sdk::types::FieldDefinition::new(
            "field_next",
            trovato_sdk::types::FieldType::RecordReference(CHAIN_TYPE.to_string()),
        );
        let topic = trovato_sdk::types::FieldDefinition::new(
            "field_topic",
            trovato_sdk::types::FieldType::CategoryReference(CHAIN_TOPICS.to_string()),
        );
        let fields = vec![next, topic];
        // A trail of three terms: every chain item names the deepest.
        app.state
            .categories()
            .create_category(trovato_kernel::models::CreateCategory {
                id: CHAIN_TOPICS.to_string(),
                label: "Chain topics".to_string(),
                description: None,
                hierarchy: Some(1),
                weight: None,
            })
            .await
            .unwrap();
        let mut parent: Option<uuid::Uuid> = None;
        for label in ["Science", "Physics", "Optics"] {
            let tag = app
                .state
                .categories()
                .create_tag(trovato_kernel::models::CreateTag {
                    category_id: CHAIN_TOPICS.to_string(),
                    label: label.to_string(),
                    description: None,
                    slug: None,
                    weight: None,
                    parent_ids: parent.map(|p| vec![p]),
                })
                .await
                .unwrap();
            parent = Some(tag.id);
        }
        let leaf = parent.expect("the deepest term");
        app.state
            .content_types()
            .replace(
                CHAIN_TYPE,
                "Reference chain probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .unwrap();
        // `compact` draws the title and the next item through `compact`.
        let compact: trovato_kernel::display::lens::LensConfig =
            serde_json::from_value(serde_json::json!({
                "fields": [
                    { "field": "title", "look": "title", "label": "hidden" },
                    { "field": "field_next", "look": "reference_lens", "label": "hidden",
                      "settings": { "lens": "compact" } },
                    { "field": "field_topic", "look": "category_trail", "label": "hidden" },
                ]
            }))
            .unwrap();
        trovato_kernel::display::store::save(&app.db, CHAIN_TYPE, "compact", &compact, &fields)
            .await
            .unwrap()
            .unwrap();
        trovato_kernel::display::store::reload(&app.db)
            .await
            .unwrap();
        // 30 items, each referencing the next: every one of the first 20
        // reaches three more through `compact` and a fourth as its label, so
        // both pages load one batch of items for each of those four steps.
        let mut chain: Vec<uuid::Uuid> = Vec::new();
        for n in (1..=30).rev() {
            let fields = match chain.last() {
                Some(next) => serde_json::json!({
                    "field_next": [next.to_string()],
                    "field_topic": [leaf.to_string()],
                }),
                None => serde_json::json!({ "field_topic": [leaf.to_string()] }),
            };
            let id = app
                .state
                .items()
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: CHAIN_TYPE.to_string(),
                        title: format!("Chain {n:02}"),
                        author_id: uuid::Uuid::nil(),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(fields),
                        stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin,
                )
                .await
                .unwrap()
                .id;
            chain.push(id);
        }
        let chain_listing = |query_id: &str, items: u32| {
            let mut query = lens_listing(query_id, items, &format!("/perf-chain/{query_id}.xml"));
            query.display.feed = None;
            query.definition.item_type = Some(CHAIN_TYPE.to_string());
            query.definition.sorts[0].field = "title".to_string();
            query.definition.sorts[0].direction = trovato_kernel::gather::SortDirection::Asc;
            query.display.layout = serde_json::from_value(serde_json::json!({
                "spread": { "name": "list" },
                "row": { "lens": "compact" },
            }))
            .expect("chain layout");
            query
        };
        let queries = [
            spread_listing("perf_ribbon_5", 5, "ribbon"),
            spread_listing("perf_ribbon_20", 20, "ribbon"),
            chain_listing("perf_chain_5", 5),
            chain_listing("perf_chain_20", 20),
        ];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the spread");
        }
        let mut visits = Vec::new();
        for (page, path) in [
            ("spread_ribbon_5", "/gather/perf_ribbon_5"),
            ("spread_ribbon_20", "/gather/perf_ribbon_20"),
            ("references_depth_3_5", "/gather/perf_chain_5"),
            ("references_depth_3_20", "/gather/perf_chain_20"),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, path).await);
            }
        }

        // Remove everything before any other test may visit.
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the spread");
        }
        trovato_kernel::display::store::delete(&app.db, CHAIN_TYPE, "compact")
            .await
            .unwrap();
        trovato_kernel::display::store::reload(&app.db)
            .await
            .unwrap();
        for id in chain {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        app.state
            .categories()
            .delete_category(CHAIN_TOPICS)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(CHAIN_TYPE)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.content_types().invalidate(CHAIN_TYPE);
        common::perf::settle().await;
        drop(alone);

        // ribbon 5 cold, warm; ribbon 20 cold, warm; chain 5 cold, warm;
        // chain 20 cold, warm.
        for (i, visit) in visits.iter().enumerate() {
            let want = if i % 4 < 2 { 5 } else { 20 };
            if i < 4 {
                // The plugin's spread, its rows through `card`, its module
                // attached once by address.
                assert_eq!(
                    visit
                        .body
                        .matches("<li class=\"spread-ribbon__item\">")
                        .count(),
                    want,
                    "{}: {}",
                    visit.key,
                    visit.body
                );
                assert_eq!(
                    visit.body.matches("class=\"lens lens--card ").count(),
                    want,
                    "{}",
                    visit.key
                );
                assert_eq!(
                    visit
                        .body
                        .matches("trovato_display_example&#x2F;js&#x2F;ribbon.js")
                        .count(),
                    1,
                    "{}",
                    visit.key
                );
            } else {
                // Every row through `compact`, and the three items it
                // reaches through `compact` too, one inside the other; the
                // fourth, past the depth limit, as its linked label.
                assert_eq!(
                    visit
                        .body
                        .matches("<li class=\"spread-list__item\">")
                        .count(),
                    want,
                    "{}: {}",
                    visit.key,
                    visit.body
                );
                assert_eq!(
                    visit.body.matches("class=\"lens lens--compact ").count(),
                    want,
                    "{}",
                    visit.key
                );
                assert_eq!(
                    visit
                        .body
                        .matches("field__item--lens lens lens--compact")
                        .count(),
                    want * 3,
                    "{}: {}",
                    visit.key,
                    visit.body
                );
                // Each of those four items draws its term's trail, every
                // term of it.
                assert_eq!(
                    visit.body.matches("Optics").count(),
                    visit.body.matches("Physics").count(),
                    "{}",
                    visit.key
                );
                assert!(
                    visit.body.matches("Optics").count() >= want * 4,
                    "{}: {}",
                    visit.key,
                    visit.body
                );
            }
            assert_eq!(
                visit.counts.plugin_calls, 0,
                "{} called a plugin",
                visit.key
            );
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3), (4, 6), (5, 7)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// The stock front page draws its promoted items through a lens at one cost
/// whatever their number: 5 promoted items and the full page of 10 run the
/// same statements, the same number of times. Its promoted selection, author
/// bylines and addresses are each one batch. The site's front page is set
/// back, and the posts demoted, when the test ends.
#[test]
fn the_promoted_front_page_costs_the_same_at_5_and_10_items() {
    use trovato_kernel::models::SiteConfig;
    run_test(async {
        let site = shared_site();
        let app = &site.app;
        let alone = site.alone().await;
        let configured = SiteConfig::front_page(&app.db)
            .await
            .expect("read the front page")
            .unwrap_or_default();
        let posts: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE type = 'blog' AND status = 1 AND promote = 0 \
             ORDER BY created DESC LIMIT 15",
        )
        .fetch_all(&app.db)
        .await
        .expect("the posts");
        assert_eq!(posts.len(), 15, "the generated site has the posts");
        {
            let pool = app.db.clone();
            let state = app.state.clone();
            let posts = posts.clone();
            let configured = configured.clone();
            // Its front page write bumps the site settings' generation.
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("UPDATE item SET promote = 0 WHERE id = ANY($1)")
                    .bind(&posts)
                    .execute(&pool)
                    .await;
                let _ = SiteConfig::set_front_page(&pool, &configured).await;
                state.front_page().clear();
            });
        }
        SiteConfig::set_front_page(&app.db, "")
            .await
            .expect("serve the stock front page");
        app.state.front_page().clear();

        let promote = |ids: &[uuid::Uuid]| {
            sqlx::query("UPDATE item SET promote = 1 WHERE id = ANY($1)")
                .bind(ids.to_vec())
                .execute(&app.db)
        };
        let mut visits = Vec::new();
        promote(&posts[..5]).await.expect("promote 5");
        for caches in BOTH {
            visits.push(
                alone
                    .visit("promoted_front_5", Visitor::Anonymous, caches, "/")
                    .await,
            );
        }
        // More promoted than the page lists: it draws its 10.
        promote(&posts[5..]).await.expect("promote 10 more");
        for caches in BOTH {
            visits.push(
                alone
                    .visit("promoted_front_10", Visitor::Anonymous, caches, "/")
                    .await,
            );
        }

        sqlx::query("UPDATE item SET promote = 0 WHERE id = ANY($1)")
            .bind(&posts)
            .execute(&app.db)
            .await
            .expect("demote the posts");
        SiteConfig::set_front_page(&app.db, &configured)
            .await
            .expect("restore the front page");
        app.state.front_page().clear();
        drop(alone);

        for (i, visit) in visits.iter().enumerate() {
            let want = if i < 2 { 5 } else { 10 };
            assert_eq!(
                visit
                    .body
                    .matches("<article class=\"lens lens--summary")
                    .count(),
                want,
                "{}: {}",
                visit.key,
                visit.body
            );
            check(visit);
        }
        for (five, ten) in [(0, 2), (1, 3)] {
            let (a, b) = (&visits[five].counts, &visits[ten].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[ten].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[ten].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[ten].key);
        }
    });
}

#[test]
fn count_files_round_trip_independently() {
    if std::env::var_os("COUNT_CHILD").is_none() {
        // Keep the child summary out of the shard timing parser, which reads the first result.
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "count_files_round_trip_independently"])
            .env("TROVATO_BLESS_COUNTS", "1")
            .env("COUNT_CHILD", "1")
            .output()
            .expect("run recording test");
        assert!(output.status.success(), "recording test failed: {output:?}");
        return;
    }
    let dir = tempfile::tempdir().expect("temporary counts");
    let key = "item.anonymous.warm";
    let original = expected(key).expect("recorded item counts");
    let mut changed = original.clone();
    changed.queries += 1;
    common::perf::write_case(dir.path(), key, &original);
    common::perf::write_case(dir.path(), "other", &original);
    let other = dir.path().join("other.toml");
    let before = std::fs::read(&other).expect("other case");
    common::perf::check_answered_in(
        &common::perf::Visit {
            status: 200,
            counts: changed.clone(),
            key: key.into(),
            body: String::new(),
        },
        200,
        dir.path(),
    );
    assert_eq!(common::perf::read_case(dir.path(), key), Some(changed));
    assert_eq!(std::fs::read(other).expect("other case"), before);
    assert_eq!(dir.path().read_dir().expect("cases").count(), 2);
}

/// The item types the B547 page is measured over: a photo with an image,
/// and a place with a latitude and a longitude.
const B547_PHOTO: &str = "perf_b547_photo";
const B547_PLACE: &str = "perf_b547_place";

/// A page with three galleries whose lightbox is one page wide sequence
/// (B547: the gather's own and two gather tiles in Content top) and a list
/// of places drawn with `open_in_maps` (a tile in Content bottom) costs the
/// same at 5 and at 20 rows each: the same statements, the same number of
/// times, and no plugin call for any row. The sequence, the group labels
/// and the maps links are markup the plan writes from rows it already has.
///
/// The test makes its two types, 20 photos with uploaded images, 20 places,
/// the places' `summary` lens, the gathers and the tiles while it holds the
/// site alone, and removes them before it lets go.
#[test]
fn page_wide_lightbox_galleries_and_a_maps_list_cost_the_same_at_5_and_20_rows() {
    use trovato_kernel::models::tile::{CreateTile, Tile};
    use trovato_sdk::types::{FieldDefinition, FieldType};
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;

        for item_type in [B547_PHOTO, B547_PLACE] {
            app.cleanup_content_type_on_exit(item_type);
            let pool = app.db.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(item_type)
                    .execute(&pool)
                    .await;
            });
        }
        {
            let pool = app.db.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = trovato_kernel::display::store::delete(&pool, B547_PLACE, "summary").await;
            });
        }
        let photo_fields = vec![FieldDefinition::new("field_image", FieldType::File)];
        let place_fields = vec![
            FieldDefinition::new("field_lat", FieldType::Float),
            FieldDefinition::new("field_lon", FieldType::Float),
        ];
        for (item_type, label, fields) in [
            (B547_PHOTO, "Page lightbox photo probe", &photo_fields),
            (B547_PLACE, "Maps place probe", &place_fields),
        ] {
            app.state
                .content_types()
                .replace(
                    item_type,
                    label,
                    None,
                    serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
                )
                .await
                .unwrap();
        }
        let lens: trovato_kernel::display::lens::LensConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "title" },
                { "field": "field_lat", "look": "open_in_maps", "label": "hidden", "settings": {
                    "longitude_field": "field_lon", "openstreetmap": true,
                    "origin_latitude": 43.47, "origin_longitude": 11.04, "origin_label": "The house",
                } },
            ],
        }))
        .expect("the places' lens");
        trovato_kernel::display::store::save(&app.db, B547_PLACE, "summary", &lens, &place_fields)
            .await
            .unwrap()
            .expect("a valid lens");

        let create = |item_type: &str, title: String, fields: serde_json::Value| {
            trovato_kernel::models::CreateItem {
                item_type: item_type.to_string(),
                title,
                author_id: uuid::Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            }
        };
        let mut files = Vec::new();
        let mut items = Vec::new();
        for n in 1..=20 {
            let up = app
                .state
                .files()
                .upload(
                    uuid::Uuid::nil(),
                    &format!("perf-b547-{n}.png"),
                    "image/png",
                    &small_png(),
                )
                .await
                .unwrap();
            let file_id = up.id;
            let store = app.state.files().clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = store.delete(file_id).await;
            });
            files.push(file_id);
            let photo = create(
                B547_PHOTO,
                format!("Room photo {n}"),
                serde_json::json!({ "field_image": file_id.to_string() }),
            );
            items.push(app.state.items().create(photo, &admin).await.unwrap().id);
            let place = create(
                B547_PLACE,
                format!("Place {n}"),
                serde_json::json!({ "field_lat": 43.0 + f64::from(n) / 100.0, "field_lon": 11.0 + f64::from(n) / 100.0 }),
            );
            items.push(app.state.items().create(place, &admin).await.unwrap().id);
        }

        let gallery = |query_id: &str, items: u32| {
            let mut query = lens_listing(query_id, items, "/unused.xml");
            query.display.feed = None;
            query.definition.item_type = Some(B547_PHOTO.to_string());
            query.display.layout = serde_json::from_value(serde_json::json!({
                "spread": { "name": "gallery", "settings": {
                    "image_field": "field_image", "caption_field": "title",
                    "sequence": "page", "group_label": "group",
                } },
                "row": { "lens": "card" },
            }))
            .expect("gallery layout");
            query
        };
        let places = |query_id: &str, items: u32| {
            let mut query = lens_listing(query_id, items, "/unused.xml");
            query.display.feed = None;
            query.definition.item_type = Some(B547_PLACE.to_string());
            query.display.layout = serde_json::from_value(serde_json::json!({
                "spread": { "name": "list" },
                "row": { "lens": "summary" },
            }))
            .expect("list layout");
            query
        };
        let queries = [
            gallery("perf_b547_5", 5),
            gallery("perf_b547_20", 20),
            places("perf_b547_places_5", 5),
            places("perf_b547_places_20", 20),
        ];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the gather");
        }
        // On each page, two more galleries in Content top and the places in
        // Content bottom, each as many rows as the page's own gallery.
        let mut tiles = Vec::new();
        for n in [5u32, 20] {
            let path = format!("/gather/perf_b547_{n}");
            for (name, region, query_id) in [
                (
                    format!("perf_b547_a_{n}"),
                    "content_top",
                    format!("perf_b547_{n}"),
                ),
                (
                    format!("perf_b547_b_{n}"),
                    "content_top",
                    format!("perf_b547_{n}"),
                ),
                (
                    format!("perf_b547_maps_{n}"),
                    "content_bottom",
                    format!("perf_b547_places_{n}"),
                ),
            ] {
                let tile = Tile::create(
                    &app.db,
                    CreateTile {
                        machine_name: name.clone(),
                        label: name,
                        region: Some(region.to_string()),
                        tile_type: Some("gather_query".to_string()),
                        config: Some(serde_json::json!({ "query_id": query_id, "items": n })),
                        visibility: Some(serde_json::json!({ "paths": [path.clone()] })),
                        weight: Some(0),
                        status: Some(1),
                        plugin: None,
                        stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                    },
                )
                .await
                .expect("create tile");
                let pool = app.db.clone();
                let id = tile.id;
                common::perf::defer_cleanup_alone(move || async move {
                    let _ = Tile::delete(&pool, id).await;
                });
                tiles.push(id);
            }
        }
        common::perf::settle().await;

        let mut visits = Vec::new();
        for (page, path) in [
            ("page_lightbox_maps_5", "/gather/perf_b547_5"),
            ("page_lightbox_maps_20", "/gather/perf_b547_20"),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, path).await);
            }
        }

        // Remove everything before any other test may visit.
        for id in tiles {
            Tile::delete(&app.db, id).await.expect("remove the tile");
        }
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the gather");
        }
        for id in items {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        trovato_kernel::display::store::delete(&app.db, B547_PLACE, "summary")
            .await
            .unwrap();
        for item_type in [B547_PHOTO, B547_PLACE] {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(item_type)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.content_types().invalidate(item_type);
        }
        for id in files {
            app.state.files().delete(id).await.unwrap();
        }
        common::perf::settle().await;
        drop(alone);

        // 5 cold, warm; 20 cold, warm.
        for (i, visit) in visits.iter().enumerate() {
            let rows = if i < 2 { 5 } else { 20 };
            for (marker, want) in [
                ("data-lightbox-item", rows * 3),
                ("data-sequence=\"page\"", 3),
                ("data-behaviour=\"open_in_maps\"", rows),
                ("&amp;mode=driving", rows),
            ] {
                assert_eq!(
                    visit.body.matches(marker).count(),
                    want,
                    "{} {marker}: {}",
                    visit.key,
                    visit.body
                );
            }
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// The place type the B627 map rows are drawn from.
const B627_PLACE: &str = "perf_b627_place";

/// A gather page of places, each row drawn with the `map` look (B627,
/// `docs/design/display.md`, "Maps"), runs the same statements, cache
/// lookups and plugin calls at 5 places and at 20: a map is drawn from the
/// row's own values and the page's assets, with no load per place and no
/// plugin call.
///
/// The test makes its type, 20 places, their `summary` lens and the two
/// gathers while it holds the site alone, and removes them before it lets go.
#[test]
fn a_page_of_maps_costs_the_same_at_5_and_20_places() {
    use trovato_sdk::types::{FieldDefinition, FieldType};
    run_test(async {
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;

        app.cleanup_content_type_on_exit(B627_PLACE);
        {
            let pool = app.db.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(B627_PLACE)
                    .execute(&pool)
                    .await;
                let _ = trovato_kernel::display::store::delete(&pool, B627_PLACE, "summary").await;
            });
        }
        let fields = vec![
            FieldDefinition::new("field_lat", FieldType::Float),
            FieldDefinition::new("field_lon", FieldType::Float),
        ];
        app.state
            .content_types()
            .replace(
                B627_PLACE,
                "Map place probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .unwrap();
        let lens: trovato_kernel::display::lens::LensConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "title" },
                { "field": "field_lat", "look": "map", "label": "hidden", "settings": {
                    "longitude_field": "field_lon", "height": "small", "openstreetmap": true,
                    "origin_latitude": 43.47, "origin_longitude": 11.04, "origin_label": "The house",
                } },
            ],
        }))
        .expect("the places' lens");
        trovato_kernel::display::store::save(&app.db, B627_PLACE, "summary", &lens, &fields)
            .await
            .unwrap()
            .expect("a valid lens");

        let mut items = Vec::new();
        for n in 1..=20 {
            let place = trovato_kernel::models::CreateItem {
                item_type: B627_PLACE.to_string(),
                title: format!("Map place {n}"),
                author_id: uuid::Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({
                    "field_lat": 43.0 + f64::from(n) / 100.0,
                    "field_lon": 11.0 + f64::from(n) / 100.0,
                })),
                stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            };
            items.push(app.state.items().create(place, &admin).await.unwrap().id);
        }

        let places = |query_id: &str, items: u32| {
            let mut query = lens_listing(query_id, items, "/unused.xml");
            query.display.feed = None;
            query.definition.item_type = Some(B627_PLACE.to_string());
            query.display.layout = serde_json::from_value(serde_json::json!({
                "spread": { "name": "list" },
                "row": { "lens": "summary" },
            }))
            .expect("list layout");
            query
        };
        let queries = [places("perf_b627_5", 5), places("perf_b627_20", 20)];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the gather");
        }
        common::perf::settle().await;

        let mut visits = Vec::new();
        for (page, path) in [
            ("page_maps_5", "/gather/perf_b627_5"),
            ("page_maps_20", "/gather/perf_b627_20"),
        ] {
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, path).await);
            }
        }

        // Remove everything before any other test may visit.
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the gather");
        }
        for id in items {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        trovato_kernel::display::store::delete(&app.db, B627_PLACE, "summary")
            .await
            .unwrap();
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(B627_PLACE)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.content_types().invalidate(B627_PLACE);
        common::perf::settle().await;
        drop(alone);

        // 5 cold, warm; 20 cold, warm. Each page attaches the map module and
        // Leaflet's stylesheet once, whatever the number of maps.
        for (i, visit) in visits.iter().enumerate() {
            let rows = if i < 2 { 5 } else { 20 };
            // Addresses as a browser reads them: Tera writes `/` as `&#x2F;`.
            let html = visit.body.replace("&#x2F;", "/");
            for (marker, want) in [
                ("data-behaviour=\"map\"", rows),
                ("class=\"map__place\"", rows),
                ("data-behaviour=\"open_in_maps\"", rows),
                ("src=\"/static/js/behaviours/map.js?v=", 1),
                ("href=\"/static/vendor/leaflet/leaflet.css?v=", 1),
                ("data-trovato-map-tiles", 1),
            ] {
                assert_eq!(
                    html.matches(marker).count(),
                    want,
                    "{} {marker}: {}",
                    visit.key,
                    visit.body
                );
            }
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// A gather page drawn through the `map` spread (B628,
/// `docs/design/display.md`, "A list with its map") runs the same
/// statements, cache lookups and plugin calls at 5 rows and at 20: a card's
/// place, number and directions are read from the gather's own row.
///
/// The counts are the same at both, and so are the plugin calls.
#[test]
fn a_list_with_its_map_costs_the_same_at_5_and_20_rows() {
    map_list_costs_the_same("perf_b628", ["page_map_list_5", "page_map_list_20"], false);
}

/// The same page with a start and a stored driving route on every place
/// (B629, `docs/design/display.md`, "Driving routes") costs the same at 5 and
/// at 20: a route is read from the gather's own row too, and nothing is asked
/// for one.
#[test]
fn a_list_with_driving_routes_costs_the_same_at_5_and_20_rows() {
    map_list_costs_the_same(
        "perf_b629",
        ["page_map_routes_5", "page_map_routes_20"],
        true,
    );
}

/// Draw a gather through the `map` spread at 5 rows and at 20 (`pages`, the
/// keys of their counts), each place with a stored route when `routes`, and
/// check the counts and that both cost the same.
///
/// The test makes its type, 20 places, their `summary` lens and the two
/// gathers, all named from `prefix`, while it holds the site alone, and
/// removes them before it lets go.
fn map_list_costs_the_same(prefix: &'static str, pages: [&'static str; 2], routes: bool) {
    use trovato_sdk::types::{FieldDefinition, FieldType};
    run_test(async move {
        let kind = format!("{prefix}_place");
        let kind = kind.as_str();
        common::hold_until_cleanup(COMMENT_ROWS.lock().await);
        let site = shared_site();
        let app = &site.app;
        let admin = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let alone = site.alone().await;

        app.cleanup_content_type_on_exit(kind);
        {
            let (pool, kind) = (app.db.clone(), kind.to_string());
            common::perf::defer_cleanup_alone(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(&kind)
                    .execute(&pool)
                    .await;
                let _ = trovato_kernel::display::store::delete(&pool, &kind, "summary").await;
            });
        }
        let fields = vec![
            FieldDefinition::new("field_lat", FieldType::Float),
            FieldDefinition::new("field_lon", FieldType::Float),
            FieldDefinition::new("field_route", FieldType::TextLong),
            FieldDefinition::new("field_drive", FieldType::Integer),
        ];
        app.state
            .content_types()
            .replace(
                kind,
                "Map place probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .unwrap();
        let lens: trovato_kernel::display::lens::LensConfig =
            serde_json::from_value(serde_json::json!({ "fields": [{ "field": "title" }] }))
                .expect("the places' lens");
        trovato_kernel::display::store::save(&app.db, kind, "summary", &lens, &fields)
            .await
            .unwrap()
            .expect("a valid lens");

        let mut items = Vec::new();
        for n in 1..=20 {
            let (lat, lon) = (43.0 + f64::from(n) / 100.0, 11.0 + f64::from(n) / 100.0);
            let mut fields = serde_json::json!({ "field_lat": lat, "field_lon": lon });
            if routes {
                fields["field_drive"] = serde_json::json!(60 + n);
                fields["field_route"] = serde_json::json!({
                    "format": "plain_text",
                    "value": format!(
                        r#"{{"type":"LineString","coordinates":[[11.04,43.47],[{lon},{lat}]]}}"#
                    ),
                });
            }
            let place = trovato_kernel::models::CreateItem {
                item_type: kind.to_string(),
                title: format!("Map place {n}"),
                author_id: uuid::Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            };
            items.push(app.state.items().create(place, &admin).await.unwrap().id);
        }

        let places = |query_id: &str, items: u32| {
            let mut query = lens_listing(query_id, items, "/unused.xml");
            query.display.feed = None;
            query.definition.item_type = Some(kind.to_string());
            query.display.layout = serde_json::from_value(serde_json::json!({
                "spread": { "name": "map", "settings": {
                    "place_field": "field_lat", "longitude_field": "field_lon",
                    "route_field": if routes { "field_route" } else { "" },
                    "route_minutes_field": if routes { "field_drive" } else { "" },
                    "openstreetmap": true, "origin_latitude": 43.47,
                    "origin_longitude": 11.04, "origin_label": "The house",
                } },
                "row": { "lens": "summary" },
            }))
            .expect("map layout");
            query
        };
        let queries = [
            places(&format!("{prefix}_5"), 5),
            places(&format!("{prefix}_20"), 20),
        ];
        for query in &queries {
            let gather = std::sync::Arc::clone(app.state.gather());
            let id = query.query_id.clone();
            common::perf::defer_cleanup_alone(move || async move {
                let _ = gather.delete_query(&id).await;
            });
            app.state
                .gather()
                .register_query(query.clone())
                .await
                .expect("register the gather");
        }
        common::perf::settle().await;

        let mut visits = Vec::new();
        for (page, query) in pages.into_iter().zip(&queries) {
            let path = format!("/gather/{}", query.query_id);
            for caches in BOTH {
                visits.push(alone.visit(page, Visitor::Anonymous, caches, &path).await);
            }
        }

        // Remove everything before any other test may visit.
        for query in &queries {
            app.state
                .gather()
                .delete_query(&query.query_id)
                .await
                .expect("remove the gather");
        }
        for id in items {
            app.state.items().delete(id, &admin).await.unwrap();
        }
        trovato_kernel::display::store::delete(&app.db, kind, "summary")
            .await
            .unwrap();
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(kind)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.content_types().invalidate(kind);
        common::perf::settle().await;
        drop(alone);

        // 5 cold, warm; 20 cold, warm: one map a page, one card a row.
        for (i, visit) in visits.iter().enumerate() {
            let rows = if i < 2 { 5 } else { 20 };
            // Addresses as a browser reads them: Tera writes `/` as `&#x2F;`.
            let html = visit.body.replace("&#x2F;", "/");
            for (marker, want) in [
                ("data-behaviour=\"map\"", 1),
                ("data-map-card", rows),
                ("data-map-show", rows),
                ("data-route=", if routes { rows } else { 0 }),
                ("class=\"map-list__time\"", if routes { rows } else { 0 }),
                ("data-behaviour=\"open_in_maps\"", rows),
                ("src=\"/static/js/behaviours/map.js?v=", 1),
                ("href=\"/static/vendor/leaflet/leaflet.css?v=", 1),
                ("data-trovato-map-tiles", 1),
            ] {
                assert_eq!(
                    html.matches(marker).count(),
                    want,
                    "{} {marker}: {}",
                    visit.key,
                    visit.body
                );
            }
            check(visit);
        }
        for (five, twenty) in [(0, 2), (1, 3)] {
            let (a, b) = (&visits[five].counts, &visits[twenty].counts);
            assert_eq!(
                a.statements, b.statements,
                "{} and {} run different statements",
                visits[five].key, visits[twenty].key
            );
            assert_eq!(a.queries, b.queries, "{}", visits[twenty].key);
            assert_eq!(a.plugin_calls, b.plugin_calls, "{}", visits[twenty].key);
        }
    });
}

/// `trovato generate --media 50` writes 50 media items of the five default
/// types, every file owned by its item; the images are published with alt
/// text but for one in ten decorative and one in ten unpublished, neither
/// with alt text; and the same options again write nothing.
#[test]
fn generate_seeds_media_items_that_own_their_files() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("genmedia").await;
        let pool = db.pool();
        // The `blog` type the generator writes posts of, and the media types
        // `trovato_media` installs through its migrations.
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('blog', 'Blog', '', true, 'Title', 'core', '{\"fields\": []}')",
        )
        .execute(pool)
        .await
        .expect("the blog type");
        let dir = common::project_root().join("plugins").join("trovato_media");
        let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join("trovato_media.info.toml"))
            .expect("parse the manifest");
        trovato_kernel::plugin::migration::run_plugin_migrations(
            pool,
            "trovato_media",
            &info,
            &dir,
        )
        .await
        .expect("install the media types");

        let options = trovato_kernel::generate::GenerateOptions {
            items: 3,
            comments: 0,
            tags: 2,
            users: 2,
            media: 50,
            tiles: 0,
            menu_links: 0,
            seed: 5,
            batch: 7,
            parallel: 2,
        };
        // The generator writes site settings, and says so to every server on
        // this process's Redis, the performance site among them.
        let alone = shared_site().alone().await;
        let report =
            trovato_kernel::generate::generate(pool, &options, "bg15cb-password-0", |_| {})
                .await
                .expect("generate");
        common::perf::settle().await;
        drop(alone);
        assert!(!report.already_present);

        let count = |sql: &'static str| async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(pool)
                .await
                .unwrap()
        };
        assert_eq!(count("SELECT count(*) FROM item WHERE kind = 5").await, 50);
        let by_type: Vec<(String, i64)> = sqlx::query_as(
            "SELECT type, count(*) FROM item WHERE kind = 5 GROUP BY type ORDER BY type",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            by_type,
            vec![
                ("audio".to_string(), 5),
                ("document".to_string(), 5),
                ("image".to_string(), 30),
                ("remote_video".to_string(), 5),
                ("video".to_string(), 5),
            ]
        );
        // Each media item of a file source owns one file, the one its source
        // field holds, and every file has its owner.
        assert_eq!(count("SELECT count(*) FROM file_managed").await, 45);
        assert_eq!(
            count(
                "SELECT count(*) FROM file_managed f JOIN item i ON i.id = f.media_id \
                 WHERE i.fields ->> 'file' = f.id::text"
            )
            .await,
            45
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM item WHERE kind = 5 AND type <> 'remote_video' \
                 AND NOT EXISTS (SELECT 1 FROM file_managed f WHERE f.media_id = item.id)"
            )
            .await,
            0
        );
        // A remote video's provider is its address's host, as a save derives
        // it.
        assert_eq!(
            count(
                "SELECT count(*) FROM item WHERE type = 'remote_video' \
                 AND fields ->> 'provider' = \
                     substring(fields -> 'url' ->> 'uri' FROM '^https?://([^/]+)')"
            )
            .await,
            5
        );
        // Every item has its one revision.
        assert_eq!(
            count(
                "SELECT count(*) FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
                 WHERE i.kind = 5 AND r.item_id = i.id"
            )
            .await,
            50
        );
        // The images: published with alt text, but 3 decorative and 3
        // unpublished, neither with alt text.
        let images: Vec<(i16, bool, bool)> = sqlx::query_as(
            "SELECT status, COALESCE((fields ->> 'decorative')::boolean, false), \
                    COALESCE(fields ->> 'alt', '') <> '' \
             FROM item WHERE type = 'image' ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let tally = |wanted: (i16, bool, bool)| images.iter().filter(|i| **i == wanted).count();
        assert_eq!(tally((1, false, true)), 24, "{images:?}");
        assert_eq!(tally((1, true, false)), 3, "{images:?}");
        assert_eq!(tally((0, false, false)), 3, "{images:?}");
        // Ids come from the seed and the row number.
        assert_eq!(
            count("SELECT count(*) FROM item WHERE id = md5('5:media:1')::uuid AND kind = 5").await,
            1
        );

        // The same options again write nothing.
        let digest = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT md5(string_agg(concat_ws('|', i.id, i.type, i.status, i.fields, f.id, \
                 f.uri, f.filesize), ',' ORDER BY i.id)) \
                 FROM item i LEFT JOIN file_managed f ON f.media_id = i.id WHERE i.kind = 5",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        };
        let before = digest().await;
        let again = trovato_kernel::generate::generate(pool, &options, "bg15cb-password-0", |_| {})
            .await
            .expect("the same options again");
        assert!(again.already_present, "the same options wrote again");
        assert_eq!(digest().await, before);
        assert_eq!(count("SELECT count(*) FROM item WHERE kind = 5").await, 50);
    });
}
