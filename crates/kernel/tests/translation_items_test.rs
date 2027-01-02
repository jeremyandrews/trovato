// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Translations as items (BG167, `docs/design/translations-as-items.md`): the
//! kind, what the database holds about it, and who may do what with one.
//!
//! The tests that need a translation put its row there themselves, so that each
//! asks the database and not the code that writes one
//! (`translation_words_test.rs`). They hold
//! what every later part stands on: one translation of an item for each
//! language, never of a comment, a submission or another translation, always on
//! its original's stage and site; and the same answer from the item check on a
//! translation as `ItemService::may_translate` gives on its original.
//!
//! Most tests make a site of their own on the `host` mode app; the ones about
//! the upgrade and about plans have a database of their own.
//!
//! Requires Postgres and Redis.

mod common;

use std::borrow::Cow;
use std::sync::Arc;

use common::own_site::{OwnSite, host_app, own_site};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::{
    ConfigEntity, ConfigItem, ConfigStorage, DirectConfigStorage,
};
use trovato_kernel::content::TranslationRefused;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_translation_items.sql";

/// The words of a row the database refused: the constraint it names.
fn refused_by<T: std::fmt::Debug>(result: Result<T, sqlx::Error>) -> String {
    let error = result.expect_err("the database refuses it");
    error
        .as_database_error()
        .and_then(|e| e.constraint())
        .unwrap_or_else(|| panic!("no constraint named: {error}"))
        .to_string()
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn admin(id: Uuid) -> UserContext {
    UserContext::administrator(id, vec!["administer site".to_string()])
}

fn holder(id: Uuid, permissions: &[&str]) -> UserContext {
    UserContext::authenticated(id, permissions.iter().map(|p| (*p).to_string()).collect())
}

/// A site of the test's own, its owner, and a type of three kinds.
struct Site {
    own: OwnSite,
    owner: Uuid,
    page: String,
    form: String,
    tag: String,
}

async fn site(label: &str) -> Site {
    let app = host_app();
    let own = own_site(label).await;
    let owner: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
            .bind(own.tenant)
            .fetch_one(&app.db)
            .await
            .expect("the site's owner");
    Site {
        owner,
        page: type_of(app, "content").await,
        form: type_of(app, "form").await,
        tag: type_of(app, "tag").await,
        own,
    }
}

/// A type of `kind`, removed with its items when the test ends.
async fn type_of(app: &TestApp, kind: &str) -> String {
    let name = format!("bg167_{kind}_{}", suffix());
    let (pool, owned) = (app.db.clone(), name.clone());
    let registry = Arc::clone(app.state.content_types());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
        registry.invalidate(&owned);
    });
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings, kind) \
         VALUES ($1, $1, 'core', '{\"fields\": []}', $2)",
    )
    .bind(&name)
    .bind(kind)
    .execute(&app.db)
    .await
    .expect("make a type");
    name
}

/// One row of `item`, as a test wants it.
#[derive(Clone)]
struct Row<'a> {
    item_type: &'a str,
    host: Option<Uuid>,
    language: &'a str,
    status: i16,
    author: Uuid,
    stage: Uuid,
    tenant: Uuid,
}

async fn put(db: impl sqlx::PgExecutor<'_>, row: Row<'_>) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
         fields, language, host_id, tenant_id) \
         VALUES ($1, $2, 'words', $3, $4, 1, 1, $5, '{}', $6, $7, $8)",
    )
    .bind(id)
    .bind(row.item_type)
    .bind(row.status)
    .bind(row.author)
    .bind(row.stage)
    .bind(row.language)
    .bind(row.host)
    .bind(row.tenant)
    .execute(db)
    .await?;
    Ok(id)
}

impl Site {
    /// A published English item of `item_type` on Live.
    fn row<'a>(&self, item_type: &'a str) -> Row<'a> {
        Row {
            item_type,
            host: None,
            language: "en",
            status: 1,
            author: self.owner,
            stage: LIVE_STAGE_ID,
            tenant: self.own.tenant,
        }
    }

    /// A published translation of `host` into `language`, on Live.
    fn words<'a>(&self, host: Uuid, language: &'a str) -> Row<'a> {
        Row {
            host: Some(host),
            language,
            ..self.row("translation")
        }
    }

    async fn page(&self) -> Uuid {
        put(&host_app().db, self.row(&self.page))
            .await
            .expect("a page")
    }
}

/// The kind is registered, searched by nothing, and its one type is offered to
/// nobody: not in a list of types, not in an export, and no role may create
/// content of it.
#[test]
fn the_kind_has_one_type_which_nobody_is_offered() {
    run_test(async {
        let app = host_app();
        let kind: (i16, bool) =
            sqlx::query_as("SELECT code, searchable FROM item_kind WHERE name = 'translation'")
                .fetch_one(&app.db)
                .await
                .expect("the kind");
        assert_eq!(kind, (8, false));
        let (settings, plugin): (Value, String) = sqlx::query_as(
            "SELECT settings, plugin FROM item_type \
             WHERE type = 'translation' AND kind = 'translation'",
        )
        .fetch_one(&app.db)
        .await
        .expect("the type");
        assert_eq!(settings, json!({ "has_page": false, "fields": [] }));
        assert_eq!(plugin, "core");

        let offered: Vec<String> = app
            .state
            .content_types()
            .list_all()
            .await
            .into_iter()
            .map(|t| t.machine_name)
            .collect();
        assert!(!offered.contains(&"translation".to_string()), "{offered:?}");
        let exported = DirectConfigStorage::new(app.db.clone())
            .list("item_type", None)
            .await
            .expect("the types an export has");
        assert!(!exported.is_empty());
        assert!(
            !exported
                .iter()
                .any(|e| matches!(e, ConfigEntity::ItemType(t) if t.type_name == "translation")),
            "an export has the type"
        );
        let granted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM role_permissions \
             WHERE permission = 'create translation content'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(granted, 0, "a role may create it as content");
        // What a version was made from is on the version, and may be unknown.
        let column: (String, String) = sqlx::query_as(
            "SELECT data_type::text, is_nullable::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'item_revision' \
             AND column_name = 'source_revision_id'",
        )
        .fetch_one(&app.db)
        .await
        .expect("the column");
        assert_eq!(column, ("uuid".to_string(), "YES".to_string()));
    });
}

/// An item has one translation for each language, wherever it is written from,
/// and its translations are deleted with it.
#[test]
fn an_item_has_one_translation_for_each_language() {
    run_test(async {
        let site = site("bg167-one").await;
        let db = &host_app().db;
        let page = site.page().await;
        put(db, site.words(page, "it")).await.expect("the first");
        put(db, site.words(page, "he"))
            .await
            .expect("another language");
        let mut draft = site.words(page, "it");
        draft.status = 0;
        for second in [site.words(page, "it"), draft] {
            assert_eq!(
                refused_by(put(db, second).await),
                "idx_item_translation_language"
            );
        }
        // Another item's is its own.
        let other = site.page().await;
        put(db, site.words(other, "it"))
            .await
            .expect("another item");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(page)
            .execute(db)
            .await
            .expect("delete the page");
        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT host_id FROM item WHERE tenant_id = $1 AND kind = 8")
                .bind(site.own.tenant)
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(left, [other]);
    });
}

/// What a translation cannot be: without an original, of a comment, of a form
/// submission, of another translation, or in the original's own language. And
/// an item that is neither a comment nor a translation is on no other.
#[test]
fn a_translation_is_of_an_item_that_can_be_translated() {
    run_test(async {
        let site = site("bg167-of").await;
        let db = &host_app().db;
        let page = site.page().await;
        let words = put(db, site.words(page, "it"))
            .await
            .expect("a translation");
        let mut comment = site.row("comment");
        comment.host = Some(page);
        let comment = put(db, comment).await.expect("a comment");
        let submission = put(db, site.row(&site.form)).await.expect("a submission");
        let tag = put(db, site.row(&site.tag)).await.expect("a tag");
        put(db, site.words(tag, "it"))
            .await
            .expect("a tag's translation");

        for (what, original) in [
            ("a comment", comment),
            ("a submission", submission),
            ("a translation", words),
        ] {
            let mut row = site.words(original, "he");
            row.status = 0;
            assert_eq!(
                refused_by(put(db, row).await),
                "item_translation_of",
                "{what}"
            );
        }
        let mut nothing = site.words(page, "he");
        nothing.host = None;
        assert_eq!(refused_by(put(db, nothing).await), "item_host_by_kind");
        assert_eq!(
            refused_by(put(db, site.words(Uuid::now_v7(), "he")).await),
            "item_host_id_fkey"
        );
        assert_eq!(
            refused_by(put(db, site.row("comment")).await),
            "item_host_by_kind"
        );
        let mut hosted = site.row(&site.page);
        hosted.host = Some(page);
        assert_eq!(refused_by(put(db, hosted).await), "item_host_by_kind");

        // The language, from both sides.
        assert_eq!(
            refused_by(put(db, site.words(page, "en")).await),
            "item_translation_own_language"
        );
        let to = async |id: Uuid, language: &str| {
            sqlx::query("UPDATE item SET language = $2 WHERE id = $1")
                .bind(id)
                .bind(language)
                .execute(db)
                .await
        };
        assert_eq!(
            refused_by(to(words, "en").await),
            "item_translation_own_language"
        );
        assert_eq!(
            refused_by(to(page, "it").await),
            "item_translation_own_language"
        );
        to(page, "he").await.expect("a language it has no words in");
        to(words, "en").await.expect("now another language");
    });
}

/// A translation on its way in holds the original's language: a change to it
/// waits, and is then refused.
#[test]
fn an_originals_language_waits_for_a_translation_being_added() {
    run_test(async {
        let site = site("bg167-lock").await;
        let db = &host_app().db;
        let page = site.page().await;
        let mut adding = db.begin().await.unwrap();
        put(&mut *adding, site.words(page, "it"))
            .await
            .expect("a translation, not committed");
        let mut changing = db.begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout = '200ms'")
            .execute(&mut *changing)
            .await
            .unwrap();
        let waited = sqlx::query("UPDATE item SET language = 'it' WHERE id = $1")
            .bind(page)
            .execute(&mut *changing)
            .await
            .expect_err("the change waits");
        let code = waited.as_database_error().and_then(|e| e.code());
        assert_eq!(code.as_deref(), Some("55P03"), "{waited}");
        changing.rollback().await.unwrap();
        adding.commit().await.unwrap();
        let after = sqlx::query("UPDATE item SET language = 'it' WHERE id = $1")
            .bind(page)
            .execute(db)
            .await;
        assert_eq!(refused_by(after), "item_translation_own_language");
    });
}

/// A translation is on its original's stage and site when a transaction
/// commits, whichever of the two was moved first.
#[test]
fn a_translation_stays_beside_its_original() {
    run_test(async {
        let site = site("bg167-beside").await;
        let elsewhere = own_site("bg167-elsewhere").await;
        let app = host_app();
        let db = &app.db;
        let stage = common::create_test_stage(app, "bg167").await;
        let pool = db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });
        let page = site.page().await;
        let words = put(db, site.words(page, "it"))
            .await
            .expect("a translation");

        // Made on another stage or site than its original.
        let mut row = site.words(page, "he");
        row.stage = stage;
        assert_eq!(refused_by(put(db, row).await), "item_translation_is_beside");
        let mut row = site.words(page, "he");
        row.tenant = elsewhere.tenant;
        row.author = Uuid::nil();
        assert_eq!(refused_by(put(db, row).await), "item_translation_is_beside");

        let to = "UPDATE item SET stage_id = $2 WHERE id = $1";
        // One of the two alone.
        for one in [page, words] {
            let moved = sqlx::query(to).bind(one).bind(stage).execute(db).await;
            assert_eq!(refused_by(moved), "item_translation_is_beside");
        }
        // Both, in either order.
        for (order, target) in [([page, words], stage), ([words, page], LIVE_STAGE_ID)] {
            let mut tx = db.begin().await.unwrap();
            for id in order {
                sqlx::query(to)
                    .bind(id)
                    .bind(target)
                    .execute(&mut *tx)
                    .await
                    .expect("not checked before the commit");
            }
            tx.commit().await.expect("both are there");
        }
    });
}

/// No path that writes an item makes a translation: each says where one is
/// written.
#[test]
fn no_write_of_an_item_makes_a_translation() {
    run_test(async {
        let site = site("bg167-paths").await;
        let app = host_app();
        let page = site.page().await;
        let words = put(&app.db, site.words(page, "it"))
            .await
            .expect("a translation");
        let count = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM item WHERE tenant_id = $1 AND kind = 8")
                .bind(site.own.tenant)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let owner = admin(site.owner);
        let items = app.state.items();
        let refused = |e: anyhow::Error| {
            assert_eq!(
                e.downcast_ref::<TranslationRefused>(),
                Some(&TranslationRefused::OfNoItem),
                "{e:#}"
            );
        };

        let input = CreateItem {
            item_type: "translation".to_string(),
            title: "Parole".to_string(),
            author_id: site.owner,
            status: Some(1),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(json!({})),
            stage_id: Some(LIVE_STAGE_ID),
            language: Some("it".to_string()),
            log: None,
        };
        let made = site.own.within(items.create(input, &owner)).await;
        refused(made.expect_err("an item save"));
        let cloned = site
            .own
            .within(items.clone_item(words, &owner, false))
            .await;
        let missing = site
            .own
            .within(items.clone_item(Uuid::now_v7(), &owner, false))
            .await;
        assert_eq!(
            cloned.expect_err("a clone").to_string(),
            missing.expect_err("no item").to_string(),
            "it is not an item to clone"
        );
        for id in [Uuid::now_v7(), words] {
            let line = json!({
                "type": "item", "id": id, "item_type": "translation", "title": "Parole",
                "author_id": site.owner, "created": 1, "changed": 1, "fields": {},
            });
            site.own
                .within(trovato_kernel::import::import(
                    &app.state,
                    format!("{line}\n").as_bytes(),
                    false,
                ))
                .await
                .expect_err("an import");
            let item: ConfigItem = serde_json::from_value(json!({
                "id": id, "type": "translation", "title": "Parole", "status": 1, "fields": {},
            }))
            .expect("a config item");
            let configured = site
                .own
                .within(async {
                    DirectConfigStorage::new(app.db.clone())
                        .save(&ConfigEntity::Item(item))
                        .await
                })
                .await;
            refused(configured.expect_err("a config item"));
        }
        assert_eq!(count().await, 1, "the one the test put there");
        let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(words)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(title, "words", "and it is as it was");

        // Nor is one found where an editor is shown an item by its id.
        let shown = site
            .own
            .within(items.load_shown(words))
            .await
            .expect("look it up");
        assert!(shown.is_none(), "{shown:?}");
    });
}

/// A submission is translated no more than a comment is, for an administrator
/// too.
#[test]
fn a_form_submission_is_not_translated() {
    run_test(async {
        let site = site("bg167-form").await;
        let app = host_app();
        let id = put(&app.db, site.row(&site.form))
            .await
            .expect("a submission");
        let items = app.state.items();
        site.own
            .within(async {
                let item = items.load(id).await.unwrap().expect("the submission");
                let owner = admin(site.owner);
                assert!(items.check_access(&item, "edit", &owner).await.unwrap());
                assert!(!items.may_translate(&item, &owner).await);
            })
            .await;
    });
}

/// The item check on a translation says what `may_translate`, the view and the
/// delete access on the original say, for every viewer and every kind of
/// original: the rule the translate screens apply today is the rule of the
/// item.
#[test]
fn the_check_on_a_translation_follows_its_original() {
    run_test(async {
        let site = site("bg167-agree").await;
        let app = host_app();
        let items = app.state.items();
        let me: Uuid = site.owner;
        let of = |permissions: &[&str]| holder(me, permissions);
        let own_edit = format!("edit own {}", site.page);
        let viewers = [
            ("a visitor", UserContext::anonymous()),
            ("a visitor who may read", {
                let mut user = UserContext::anonymous();
                user.permissions.push("access content".to_string());
                user
            }),
            ("a member", of(&["access content"])),
            ("a translator", of(&["access content", "translate content"])),
            ("a translator who may not read", of(&["translate content"])),
            ("an author", of(&["access content", &own_edit])),
            ("an editor", of(&["access content", "edit any content"])),
            (
                "an editor of drafts",
                of(&["view any content", "edit any content", "delete any content"]),
            ),
            (
                "grants on translations as content",
                of(&[
                    "view any translation",
                    "edit any translation",
                    "delete any translation",
                    "create translation content",
                ]),
            ),
            (
                "a media editor",
                of(&["administer media", "translate content"]),
            ),
            ("the administrator", admin(me)),
        ];
        let mut asked = 0;
        let mut allowed = 0;
        for item_type in [&site.page, &site.tag] {
            for (original_status, author) in [(1, me), (0, me), (1, Uuid::nil()), (0, Uuid::nil())]
            {
                let original = Row {
                    status: original_status,
                    author,
                    ..site.row(item_type)
                };
                let original = put(&app.db, original).await.expect("an original");
                for (language, status) in [("it", 1), ("he", 0)] {
                    // Its author is the viewer, which must open nothing.
                    let words = Row {
                        status,
                        ..site.words(original, language)
                    };
                    let words = put(&app.db, words).await.expect("a translation");
                    for (who, viewer) in &viewers {
                        site.own
                            .within(async {
                                let original = found(items, original).await;
                                let words = found(items, words).await;
                                let check = async |item: &Item, operation: &str| {
                                    items.check_access(item, operation, viewer).await.unwrap()
                                };
                                let translates = items.may_translate(&original, viewer).await;
                                let reads = check(&original, "view").await;
                                let case = format!(
                                    "{who}, {item_type} status {original_status} by {author}, \
                                     words status {status}"
                                );
                                for write in ["create", "edit", "update"] {
                                    assert_eq!(
                                        check(&words, write).await,
                                        translates || viewer.is_admin(),
                                        "{write}: {case}"
                                    );
                                }
                                assert_eq!(
                                    check(&words, "view").await,
                                    translates || (status == 1 && reads),
                                    "view: {case}"
                                );
                                assert_eq!(
                                    check(&words, "delete").await,
                                    check(&original, "delete").await,
                                    "delete: {case}"
                                );
                                asked += 5;
                                allowed += usize::from(translates);
                            })
                            .await;
                    }
                }
            }
        }
        assert_eq!(asked, 2 * 4 * 2 * viewers.len() * 5);
        assert!(allowed > 0 && allowed < asked / 5, "{allowed} of {asked}");
    });
}

async fn found(items: &trovato_kernel::content::ItemService, id: Uuid) -> Item {
    items.load(id).await.unwrap().expect("the item")
}

// =============================================================================
// The indexes of the listings
// =============================================================================

/// The indexes that serve listings hold no translation, and a statement that
/// leaves translations out in any of the ways the kernel writes it is served by
/// them.
#[test]
fn a_listing_index_holds_no_translation_and_serves_every_listing() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg167_plan").await;
        let pool = db.pool();
        let whole: Vec<String> = sqlx::query_scalar(
            "SELECT i.relname::text FROM pg_index x \
             JOIN pg_class i ON i.oid = x.indexrelid \
             WHERE x.indrelid = 'item'::regclass AND x.indpred IS NULL ORDER BY 1",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        // One entry for each item: the key, the foreign keys and what is asked
        // of any item by its site.
        assert_eq!(
            whole,
            [
                "idx_item_author",
                "idx_item_group",
                "idx_item_language",
                "idx_item_site_page",
                "idx_item_stage",
                "idx_item_status",
                "idx_item_tenant_id",
                "idx_item_type",
                "item_pkey",
            ],
            "an index over every item holds every translation: give it a condition"
        );

        // The tables are empty, so the planner is asked which indexes it may
        // use, not which it finds cheapest: each index is asked for alone, in a
        // transaction that drops the others and is rolled back.
        let mut conn = pool.acquire().await.unwrap();
        sqlx::raw_sql("SET enable_seqscan = off")
            .execute(&mut *conn)
            .await
            .unwrap();
        let content = trovato_kernel::content::kind::listable_predicate();
        let alone = trovato_kernel::content::kind::standalone_predicate();
        let media = trovato_kernel::content::kind::media_predicate_qualified();
        let named = trovato_kernel::content::kind::kinds_predicate(&["media".to_string()]);
        for (index, rest) in [
            ("idx_item_no_profile_created", "ORDER BY created"),
            ("idx_item_no_profile_changed", "ORDER BY changed"),
            ("idx_item_listed_created", "ORDER BY created"),
            ("idx_item_listed_changed", "ORDER BY changed"),
            ("idx_item_listed_fields", "AND fields @> '{\"a\": 1}'"),
        ] {
            sqlx::raw_sql("BEGIN").execute(&mut *conn).await.unwrap();
            leave_only(&mut conn, index).await;
            // What the build before profiles says of a gather that names its
            // kinds, and this one of a gather that names profiles.
            let profiles = trovato_kernel::content::kind::kinds_predicate(&["profile".to_string()]);
            if index.starts_with("idx_item_listed_") {
                let plan = plan(&mut conn, &format!("{profiles} {rest}")).await;
                assert!(plan.contains(index), "{profiles} {rest}:\n{plan}");
            }
            for kind in [content, alone, media, &named] {
                let plan = plan(&mut conn, &format!("{kind} {rest}")).await;
                assert!(plan.contains(index), "{kind} {rest}:\n{plan}");
            }
            sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await.unwrap();
        }
        // A search asks for the items' own words, of content or of any kind, and for the
        // comments' entries.
        for (index, kinds) in [
            ("idx_item_content_words", "kind = 0"),
            ("idx_item_hostless_words", "host_id IS NULL"),
            ("idx_item_comment_words", "kind = 1"),
        ] {
            sqlx::raw_sql("BEGIN").execute(&mut *conn).await.unwrap();
            leave_only(&mut conn, index).await;
            let words = "search_vector @@ to_tsquery('english', 'word')";
            let plan = plan(&mut conn, &format!("{kinds} AND {words}")).await;
            assert!(plan.contains(index), "{kinds}:\n{plan}");
            sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await.unwrap();
        }
        // What only content is read by. By title nothing else is listed.
        for (index, rest) in [
            ("idx_item_content_created", "ORDER BY created DESC, id DESC"),
            ("idx_item_content_changed", "ORDER BY changed DESC, id DESC"),
            (
                "idx_item_content_title",
                "ORDER BY lower(title) COLLATE trovato_natural",
            ),
        ] {
            sqlx::raw_sql("BEGIN").execute(&mut *conn).await.unwrap();
            leave_only(&mut conn, index).await;
            let plan = plan(&mut conn, &format!("{content} {rest}")).await;
            assert!(plan.contains(index), "{content} {rest}:\n{plan}");
            sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await.unwrap();
        }
    });
}

/// Drops every index of `item` but `keep`, on a scratch database.
async fn leave_only(conn: &mut sqlx::PgConnection, keep: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DO $$ DECLARE i text; BEGIN \
         ALTER TABLE item DROP CONSTRAINT item_pkey CASCADE; \
         FOR i IN SELECT c.relname FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid \
             WHERE x.indrelid = 'item'::regclass AND c.relname <> '{keep}' \
         LOOP EXECUTE format('DROP INDEX %I', i); END LOOP; END $$"
    )))
    .execute(conn)
    .await
    .expect("leave one index");
}

async fn plan(conn: &mut sqlx::PgConnection, condition: &str) -> String {
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN SELECT id FROM item WHERE {condition} LIMIT 20"
    )))
    .fetch_all(conn)
    .await
    .expect("explain the listing");
    plan.join("\n")
}

// =============================================================================
// The migration
// =============================================================================

/// The migrations, up to and without `limit` when one is given.
async fn migrate(pool: &PgPool, limit: Option<i64>) -> Result<(), sqlx::migrate::MigrateError> {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await?;
    if let Some(limit) = limit {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < limit)
                .cloned()
                .collect(),
        );
    }
    // A connection of its own, closed after, as one `trovato migrate` has: a
    // run that fails leaves its connection holding the lock of migrations.
    let own = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*pool.connect_options()).clone())
        .await?;
    let done = migrator.run(&own).await;
    own.close().await;
    done
}

/// What the upgrade cannot take is told in its own words, and nothing of it is
/// written: a type of the name `translation`, the network's or a site's, and a
/// comment on nothing.
#[test]
fn the_upgrade_stops_at_what_it_cannot_take() {
    run_test(async {
        let version: i64 =
            std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .find(|name| name.ends_with(MIGRATION))
                .and_then(|name| name.split_once('_')?.0.parse().ok())
                .expect("the migration");
        let stray = Uuid::now_v7();
        let comment = format!(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
             fields) VALUES ('{stray}', 'comment', 'stray', 1, \
             '00000000-0000-0000-0000-000000000000', 1, 1, '{LIVE_STAGE_ID}', '{{}}')"
        );
        for (label, taken, tells) in [
            (
                "bg167_mig_net",
                "INSERT INTO item_type (type, label, plugin, settings, kind) \
                 VALUES ('translation', 'Our words', 'core', '{\"fields\": []}', 'content')",
                "Our words".to_string(),
            ),
            (
                "bg167_mig_site",
                "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                 SELECT id, 'translation', 'Our words', '{\"fields\": []}' FROM tenant LIMIT 1",
                "Our words".to_string(),
            ),
            ("bg167_mig_stray", comment.as_str(), stray.to_string()),
        ] {
            let db = trovato_test_utils::ScratchDb::create(label).await;
            let pool = db.pool();
            migrate(pool, Some(version))
                .await
                .expect("the kernel before");
            sqlx::query(sqlx::AssertSqlSafe(taken))
                .execute(pool)
                .await
                .expect("what is in the way");
            let e = migrate(pool, None).await.expect_err("the upgrade stops");
            let told = format!("{:#}", anyhow::Error::from(e));
            assert!(told.contains(&tells), "{label}: {told}");
            assert!(told.contains("UPGRADING.md"), "{label}: {told}");
            let kinds: i64 =
                sqlx::query_scalar("SELECT count(*) FROM item_kind WHERE name = 'translation'")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(kinds, 0, "nothing of the migration is there");
            if label == "bg167_mig_stray" {
                continue;
            }

            // The cure `UPGRADING.md` gives, as it is shipped, and then
            // the upgrade goes on. The items keep all they had but the name of
            // their type.
            let item = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, tenant_id) SELECT $1, 'translation', 'Kept', 1, $2, 1, 1, $3, \
                 '{\"body\": \"every word\"}', id FROM tenant LIMIT 1",
            )
            .bind(item)
            .bind(Uuid::nil())
            .bind(LIVE_STAGE_ID)
            .execute(pool)
            .await
            .expect("an item of the type");
            let row = async || -> Value {
                sqlx::query_scalar("SELECT to_jsonb(i) - 'type' FROM item i WHERE id = $1")
                    .bind(item)
                    .fetch_one(pool)
                    .await
                    .unwrap()
            };
            let before = row().await;
            let granted = async || -> Vec<(String, String)> {
                sqlx::query_as(
                    "SELECT r.machine_name, p.permission FROM role_permissions p \
                     JOIN roles r ON r.id = p.role_id \
                     WHERE p.permission LIKE 'create %' AND (p.permission LIKE '%translation content' \
                       OR p.permission LIKE '%article_translation content') \
                     ORDER BY 1, 2",
                )
                .fetch_all(pool)
                .await
                .unwrap()
            };
            sqlx::query(
                "INSERT INTO role_permissions (role_id, permission) \
                 SELECT id, 'create translation content' FROM roles WHERE machine_name = 'authenticated' \
                 ON CONFLICT DO NOTHING",
            )
            .execute(pool)
            .await
            .unwrap();
            // A network type's; a site's is no `create` of the network's roles.
            let network = label == "bg167_mig_net";
            let held: Vec<_> = granted()
                .await
                .into_iter()
                .map(|(role, _)| (role, "create article_translation content".to_string()))
                .collect();
            assert!(!held.is_empty(), "{label}");
            assert_eq!(
                held.iter().any(|(role, _)| role == "system"),
                network,
                "{label}: {held:?}"
            );
            let mut cure = rename_of_the_upgrade_notes();
            if label == "bg167_mig_site" {
                let site: String = sqlx::query_scalar("SELECT machine_name FROM tenant LIMIT 1")
                    .fetch_one(pool)
                    .await
                    .unwrap();
                let network = "SET LOCAL rename.site = '';";
                assert!(cure.contains(network));
                cure = cure.replace(network, &format!("SET LOCAL rename.site = '{site}';"));
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(cure))
                .execute(pool)
                .await
                .expect("rename the type");
            migrate(pool, None).await.expect("the upgrade goes on");
            // Every value the row held, kept: a migration that sorts later may
            // add a column of its own.
            let after = row().await;
            let kept: serde_json::Map<String, Value> = before
                .as_object()
                .expect("a row")
                .keys()
                .map(|k| (k.clone(), after[k].clone()))
                .collect();
            assert_eq!(Value::Object(kept), before, "{label}");
            let of: String = sqlx::query_scalar("SELECT type FROM item WHERE id = $1")
                .bind(item)
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(of, "article_translation");
            if network {
                assert_eq!(granted().await, held, "{label}: who may make them");
            }
        }
    });
}

/// The script the upgrade notes name, which renames an item type `translation`.
/// It runs on the schema before the migration, which later ones do not change.
fn rename_of_the_upgrade_notes() -> String {
    let script = "scripts/upgrade/rename-translation-type.sql";
    std::fs::read_to_string(common::project_root().join(script)).unwrap()
}
