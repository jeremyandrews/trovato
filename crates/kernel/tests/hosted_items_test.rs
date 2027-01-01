// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! What happens to an item's translations when the item is moved between
//! stages, published, discarded, deleted, or when a publish is undone (BG167,
//! `docs/design/translations-as-items.md`, "Deleting things" and "On a stage").
//!
//! A translation is an item on its original. The tests put the rows there, each
//! with more than one version, and then do to the original what an editor does. What they hold: no version of a
//! translation is lost by a deletion that is undone, by an undo, by a publish
//! or by one that fails halfway; a deletion on a stage is in conflict when a
//! translation was added or saved since; and a translation saved at the same
//! moment is either kept or refused, never lost in silence, and never a
//! deadlock.
//!
//! Each test makes its own type, stages, items and language and removes them.
//!
//! Requires Postgres and Redis.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{Item, UpdateItem};
use trovato_kernel::stage::review::{DiscardChanged, PublishOutcome, StaleReview, resolution_from};
use trovato_kernel::stage::{ConflictResolution, StageService};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// =============================================================================
// Fixtures
// =============================================================================

/// The kernel account with no rows of its own: the author of every item here.
const NOBODY: Uuid = Uuid::nil();

fn editor() -> UserContext {
    UserContext::administrator(NOBODY, vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// One test's rows: a type with a reference field, and every stage and publish
/// it makes, removed when it ends.
struct Site {
    app: &'static TestApp,
    page: String,
    stages: Arc<Mutex<Vec<Uuid>>>,
    publishes: Arc<Mutex<Vec<Uuid>>>,
    languages: Arc<Mutex<Vec<String>>>,
}

impl Site {
    async fn new() -> Self {
        let app = shared_app().await;
        let page = format!("bg167c2_{}", suffix());
        let stages: Arc<Mutex<Vec<Uuid>>> = Arc::default();
        let publishes: Arc<Mutex<Vec<Uuid>>> = Arc::default();
        let languages: Arc<Mutex<Vec<String>>> = Arc::default();
        app.cleanup_content_type_on_exit(&page);
        let (pool, of_type) = (app.db.clone(), page.clone());
        let (on, records, added) = (
            Arc::clone(&stages),
            Arc::clone(&publishes),
            Arc::clone(&languages),
        );
        defer_cleanup(move || async move {
            let (on, records) = (on.lock().unwrap().clone(), records.lock().unwrap().clone());
            let added = added.lock().unwrap().clone();
            // Translations go with the items, and a language and a stage are
            // held by what is in them.
            sqlx::query(
                "WITH gone AS (DELETE FROM item WHERE type = $1 RETURNING id) \
                 DELETE FROM url_alias WHERE source IN (SELECT '/item/' || id FROM gone)",
            )
            .bind(&of_type)
            .execute(&pool)
            .await
            .expect("remove the items");
            for sql in [
                "DELETE FROM url_alias WHERE stage_id = ANY($1)",
                "DELETE FROM stage_publish WHERE stage_id = ANY($1)",
                "DELETE FROM stage_item_revision WHERE stage_id = ANY($1)",
                "DELETE FROM stage_deletion WHERE stage_id = ANY($1)",
                "DELETE FROM category_tag WHERE id = ANY($1) AND category_id = 'stages'",
            ] {
                sqlx::query(sql)
                    .bind(&on)
                    .execute(&pool)
                    .await
                    .unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            sqlx::query("DELETE FROM stage_publish WHERE id = ANY($1)")
                .bind(&records)
                .execute(&pool)
                .await
                .expect("remove the publishes");
            sqlx::query("DELETE FROM language WHERE id = ANY($1)")
                .bind(&added)
                .execute(&pool)
                .await
                .expect("remove the languages");
        });
        app.state
            .content_types()
            .replace(
                &page,
                &page,
                None,
                json!({ "fields": [{ "field_name": "field_ref",
                    "field_type": { "RecordReference": page }, "label": "Ref" }] }),
            )
            .await
            .expect("register the type");
        Self {
            app,
            page,
            stages,
            publishes,
            languages,
        }
    }

    fn db(&self) -> &PgPool {
        &self.app.db
    }

    fn stages(&self) -> &Arc<StageService> {
        self.app.stage()
    }

    async fn stage(&self) -> Uuid {
        let id = common::create_test_stage(self.app, "bg167c2").await;
        self.stages.lock().unwrap().push(id);
        id
    }

    /// A published English item on `stage`, with one version.
    async fn item(&self, stage: Uuid, title: &str) -> Uuid {
        let id = Uuid::now_v7();
        insert(self.db(), id, &self.page, None, "en", stage, title, None).await;
        save(self.db(), id, title, None).await;
        id
    }

    /// A link of the main menu to `path`, on Live, removed when the test ends.
    async fn link(&self, path: &str, title: &str) -> Uuid {
        self.link_on(LIVE_STAGE_ID, path, title).await
    }

    /// The same on `stage`.
    async fn link_on(&self, stage: Uuid, path: &str, title: &str) -> Uuid {
        let id = Uuid::now_v7();
        let db = self.db().clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await
                .expect("remove the link");
        });
        let tenant = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        common::menu_links::put(
            self.db(),
            &[common::menu_links::Link {
                id,
                created: 100,
                changed: 100,
                stage_id: stage,
                ..common::menu_links::Link::new(tenant, "main", path, title)
            }],
        )
        .await;
        id
    }

    /// A translation of `original` with two versions, the second current.
    async fn words(&self, original: Uuid, language: &str, refers_to: Option<Uuid>) -> Uuid {
        let id = Uuid::now_v7();
        let stage = stage_of(self.db(), original).await.expect("the original");
        insert(
            self.db(),
            id,
            "translation",
            Some(original),
            language,
            stage,
            &format!("{language}, first"),
            refers_to,
        )
        .await;
        save(self.db(), id, &format!("{language}, first"), refers_to).await;
        save(self.db(), id, &format!("{language}, second"), refers_to).await;
        if let Some(target) = refers_to {
            sqlx::query(
                "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                 source_live_published, tenant_id) \
                 SELECT $1, id, 'field_ref', stage_id, stage_id = $3, tenant_id \
                 FROM item WHERE id = $2",
            )
            .bind(target)
            .bind(id)
            .bind(LIVE_STAGE_ID)
            .execute(self.db())
            .await
            .expect("the translation's reference");
        }
        id
    }

    /// A language of the test's own.
    async fn language(&self) -> String {
        let id = format!("x{}", &suffix()[8..]);
        self.languages.lock().unwrap().push(id.clone());
        add_language(self.db(), &id).await;
        id
    }

    /// Publish `stage` as reviewed, conflicts skipped; the record's id.
    async fn publish(&self, stage: Uuid) -> Uuid {
        let skip = resolution_from(&[], false);
        let review = self
            .stages()
            .review(stage, &editor(), &skip)
            .await
            .expect("review");
        let outcome = self
            .stages()
            .publish_reviewed(stage, &editor(), &skip, &review.fingerprint)
            .await
            .expect("publish");
        self.published(&outcome)
    }

    fn published(&self, outcome: &PublishOutcome) -> Uuid {
        let id = outcome
            .publish_id
            .unwrap_or_else(|| panic!("it published: {:?}", outcome.result));
        self.publishes.lock().unwrap().push(id);
        id
    }

    /// The review of `publish`'s undo, as JSON, with `overwrite`.
    async fn undo_review(&self, publish: Uuid, overwrite: &[String]) -> Value {
        let (stage, review) = self
            .stages()
            .undo_review(publish, &editor(), &resolution_from(overwrite, false))
            .await
            .expect("undo review");
        self.stages.lock().unwrap().push(stage);
        serde_json::to_value(review).unwrap()
    }

    async fn undo(&self, publish: Uuid, overwrite: &[String]) -> Uuid {
        let review = self.undo_review(publish, overwrite).await;
        let outcome = self
            .stages()
            .undo(
                publish,
                &editor(),
                &resolution_from(overwrite, false),
                review["fingerprint"].as_str().unwrap(),
            )
            .await
            .expect("undo");
        self.published(&outcome)
    }

    /// Undo `publish`, which has no conflict.
    async fn undo_clean(&self, publish: Uuid) -> Uuid {
        let review = self.undo_review(publish, &[]).await;
        assert_eq!(review["conflicts"], json!([]), "a clean undo");
        self.undo(publish, &[]).await
    }

    async fn delete_on(&self, stage: Uuid, item: Uuid, at: i64) {
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ($1, 'item', $2, $3)",
        )
        .bind(stage)
        .bind(item.to_string())
        .bind(at)
        .execute(self.db())
        .await
        .expect("record a deletion");
    }

    /// Delete `item` from Live by a publish; the publish.
    async fn publish_deletion(&self, item: Uuid) -> Uuid {
        let stage = self.stage().await;
        self.delete_on(stage, item, now() + 60).await;
        self.publish(stage).await
    }
}

#[allow(clippy::too_many_arguments)] // One row's columns.
async fn insert(
    db: &PgPool,
    id: Uuid,
    item_type: &str,
    host: Option<Uuid>,
    language: &str,
    stage: Uuid,
    title: &str,
    refers_to: Option<Uuid>,
) {
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
         fields, language, host_id) VALUES ($1, $2, $3, 1, $4, 100, 100, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(NOBODY)
    .bind(stage)
    .bind(fields(refers_to))
    .bind(language)
    .bind(host)
    .execute(db)
    .await
    .expect("insert an item");
}

fn fields(refers_to: Option<Uuid>) -> Value {
    refers_to.map_or(json!({}), |id| json!({ "field_ref": id.to_string() }))
}

/// A new version of item `id`, made its current one, as a save makes it.
async fn save(
    db: impl sqlx::Acquire<'_, Database = sqlx::Postgres>,
    id: Uuid,
    title: &str,
    refers_to: Option<Uuid>,
) {
    let revision = Uuid::now_v7();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
         VALUES ($1, $2, $3, $4, 1, $5, 100)",
    )
    .bind(revision)
    .bind(id)
    .bind(NOBODY)
    .bind(title)
    .bind(fields(refers_to))
    .execute(&mut *tx)
    .await
    .expect("a version");
    sqlx::query("UPDATE item SET current_revision_id = $1, title = $2, fields = $3 WHERE id = $4")
        .bind(revision)
        .bind(title)
        .bind(fields(refers_to))
        .bind(id)
        .execute(&mut *tx)
        .await
        .expect("make it current");
    tx.commit().await.unwrap();
}

async fn add_language(db: &PgPool, id: &str) {
    sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ($1, $1, 90, FALSE, 'ltr')",
    )
    .bind(id)
    .execute(db)
    .await
    .expect("a language");
}

async fn stage_of(db: &PgPool, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
        .unwrap()
}

/// Everything the database holds of the translations of `original` but the
/// stage they are on: rows, every version, publish history and references.
async fn words_of(db: &PgPool, original: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT COALESCE(jsonb_agg(jsonb_build_object( \
             'row', to_jsonb(t) - 'stage_id' - 'search_vector', \
             'versions', (SELECT jsonb_agg(to_jsonb(r) ORDER BY r.id) \
                          FROM item_revision r WHERE r.item_id = t.id), \
             'published', (SELECT jsonb_agg(to_jsonb(p)) \
                           FROM stage_published_revision p WHERE p.item_id = t.id), \
             'refers_to', (SELECT jsonb_agg(jsonb_build_array(f.target_id, f.field, \
                               f.stage_id = t.stage_id) ORDER BY f.target_id) \
                           FROM item_reference f WHERE f.source_id = t.id)) \
             ORDER BY t.language), '[]') \
         FROM item t WHERE t.host_id = $1 AND t.kind = 8",
    )
    .bind(original)
    .fetch_one(db)
    .await
    .unwrap()
}

/// The stages the translations of `original` are on, each once.
async fn stages_of_words(db: &PgPool, original: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT DISTINCT stage_id FROM item WHERE host_id = $1 AND kind = 8")
        .bind(original)
        .fetch_all(db)
        .await
        .unwrap()
}

fn move_to(stage: Uuid) -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id: Some(stage),
        author_id: None,
        created: None,
    }
}

/// Wait until something waits for a lock that `holder` has.
async fn until_blocked(db: &PgPool, holder: i32) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))",
            )
            .bind(holder)
            .fetch_one(db)
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("nothing waited for the translation being saved");
}

/// A save of translation `id` that has locked its row and not finished, as the
/// kernel's item save holds it.
struct Saving {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pid: i32,
    id: Uuid,
}

impl Saving {
    async fn start(db: &PgPool, id: Uuid) -> Self {
        let mut tx = db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        Self { tx, pid, id }
    }

    async fn finish(mut self, title: &str) {
        save(&mut *self.tx, self.id, title, None).await;
        self.tx.commit().await.unwrap();
    }
}

/// The titles of the versions of `id`, oldest first.
async fn versions(db: &PgPool, id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM item_revision WHERE item_id = $1 ORDER BY id")
        .bind(id)
        .fetch_all(db)
        .await
        .unwrap()
}

/// The conflicts of `review`, a review as JSON, as `(code, key)`.
fn conflicts(review: &Value) -> Vec<(String, String)> {
    review["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["code"].as_str().unwrap().to_string(),
                c["entity_key"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn live_modified(item: Uuid) -> Vec<(String, String)> {
    vec![("live_modified".to_string(), format!("item:{item}"))]
}

// =============================================================================
// Moves
// =============================================================================

/// An item moved to a stage and back takes every translation with it, each with
/// its versions and references as they were, and this server's copies of them
/// are read again.
#[test]
fn a_stage_move_takes_the_translations() {
    run_test(async {
        let site = Site::new().await;
        let (db, items) = (site.db(), site.app.state.items());
        let target = site.item(LIVE_STAGE_ID, "Target").await;
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let other = site.item(LIVE_STAGE_ID, "Another page").await;
        let mut words = Vec::new();
        for language in ["it", "he", &site.language().await] {
            words.push(site.words(page, language, Some(target)).await);
        }
        let others = site.words(other, "it", None).await;
        let before = words_of(db, page).await;
        let stage = site.stage().await;
        for id in &words {
            items.load(*id).await.unwrap().expect("in the cache");
        }

        for (to, others_on) in [(stage, LIVE_STAGE_ID), (LIVE_STAGE_ID, LIVE_STAGE_ID)] {
            items
                .update(page, move_to(to), &editor())
                .await
                .expect("move the page")
                .expect("the page");
            assert_eq!(stage_of(db, page).await, Some(to));
            assert_eq!(stages_of_words(db, page).await, [to]);
            assert_eq!(words_of(db, page).await, before, "nothing else changed");
            assert_eq!(stage_of(db, others).await, Some(others_on));
            for id in &words {
                let read = items.load(*id).await.unwrap().expect("the translation");
                assert_eq!(read.stage_id, to, "the copy this server keeps");
            }
        }
    });
}

/// A publish takes a new item's translations to Live inside the item's entry:
/// the review names them, and they are no change of their own. The undo removes
/// them with the item, and the undo of the undo brings back every version.
#[test]
fn a_publish_and_its_undo_carry_the_translations() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let target = site.item(LIVE_STAGE_ID, "Target").await;
        let stage = site.stage().await;
        let page = site.item(stage, "Page").await;
        let words = site.words(page, "it", Some(target)).await;
        site.words(page, "he", None).await;
        let before = words_of(db, page).await;

        let review = site
            .stages()
            .review(stage, &editor(), &ConflictResolution::Cancel)
            .await
            .unwrap();
        let text = trovato_kernel::stage::review::render_text(&review);
        assert!(
            text.contains("with its translation \u{201c}it, second\u{201d} (it)"),
            "{text}"
        );
        let review = serde_json::to_value(review).unwrap();
        assert_eq!(review["counts"]["items_new"], 1);
        assert_eq!(review["counts"]["steps"], 1);
        assert_eq!(review["conflicts"], json!([]));
        let shown: Vec<&str> = review["items"][0]["translations"]
            .as_array()
            .expect("its translations")
            .iter()
            .map(|t| t["language"].as_str().unwrap())
            .collect();
        assert_eq!(shown, ["he", "it"]);

        let published = site.publish(stage).await;
        assert_eq!(stage_of(db, page).await, Some(LIVE_STAGE_ID));
        assert_eq!(stages_of_words(db, page).await, [LIVE_STAGE_ID]);
        assert_eq!(words_of(db, page).await, before);
        let live: bool = sqlx::query_scalar(
            "SELECT source_live_published FROM item_reference WHERE source_id = $1",
        )
        .bind(words)
        .fetch_one(db)
        .await
        .unwrap();
        assert!(live, "its reference is of a published item on Live");
        let record = site
            .stages()
            .publish_record(published)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.counts.items_published, 1, "one item published");

        let undone = site.undo_clean(published).await;
        assert_eq!(stage_of(db, page).await, None);
        assert_eq!(words_of(db, page).await, json!([]));
        site.undo_clean(undone).await;
        assert_eq!(stage_of(db, page).await, Some(LIVE_STAGE_ID));
        assert_eq!(words_of(db, page).await, before);
    });
}

/// A publish that deletes an item says its translations go with it, and its
/// undo brings each one back with its own id, every version, its publish
/// history and its references. A draft that waits is one of the versions.
#[test]
fn a_published_deletion_that_is_undone_loses_no_version() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let target = site.item(LIVE_STAGE_ID, "Target").await;
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let italian = site.words(page, "it", Some(target)).await;
        site.words(page, "he", None).await;
        // Every language's address leads to the original.
        for language in ["en", "it"] {
            sqlx::query(
                "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
                 VALUES ($1, $2, $3, $4, $5, 1)",
            )
            .bind(Uuid::now_v7())
            .bind(format!("/item/{page}"))
            .bind(format!("/bg167c2-{}-{language}", suffix()))
            .bind(language)
            .bind(LIVE_STAGE_ID)
            .execute(db)
            .await
            .unwrap();
        }
        let addresses = async || {
            sqlx::query_scalar::<_, String>(
                "SELECT alias || language FROM url_alias WHERE source = $1 AND stage_id = $2 \
                 ORDER BY 1",
            )
            .bind(format!("/item/{page}"))
            .bind(LIVE_STAGE_ID)
            .fetch_all(db)
            .await
            .unwrap()
        };
        let had = addresses().await;
        assert_eq!(had.len(), 2);
        sqlx::query(
            "INSERT INTO stage_published_revision (revision_id, item_id, published_at, \
             publish_order) SELECT current_revision_id, id, 5, id FROM item WHERE id = $1",
        )
        .bind(italian)
        .execute(db)
        .await
        .unwrap();
        // A draft that waits beside the Italian words.
        let draft = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
             log, moderation_state) \
             SELECT $1, id, author_id, 'it, draft', 0, '{}', $3, 'Draft', 'draft' \
             FROM item WHERE id = $2",
        )
        .bind(draft)
        .bind(italian)
        .bind(now())
        .execute(db)
        .await
        .unwrap();
        let waits = async || {
            let items = site.app.state.items();
            let words = items.translation_in_work(page, "it").await.unwrap();
            words.and_then(|w| w.waiting).and_then(|w| w.version)
        };
        assert_eq!(waits().await, Some(draft));
        let before = words_of(db, page).await;

        let stage = site.stage().await;
        site.delete_on(stage, page, now() + 60).await;
        let skip = resolution_from(&[], false);
        let review = site.stages().review(stage, &editor(), &skip).await.unwrap();
        let goes = &review
            .groups()
            .into_iter()
            .find(|g| g.kind == "deletions")
            .unwrap()
            .entries[0]
            .takes_with;
        for named in [
            "The translation \u{201c}he, second\u{201d} (he)",
            "The translation \u{201c}it, second\u{201d} (it)",
        ] {
            assert!(goes.contains(&named.to_string()), "{goes:?}");
        }

        let published = site.publish(stage).await;
        assert_eq!(words_of(db, page).await, json!([]), "gone with the page");
        assert!(addresses().await.is_empty(), "and its addresses");
        let record = site
            .stages()
            .publish_record(published)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            trovato_kernel::stage::undo::UndoCounts::of(&record.undo).sentence(),
            "1 deleted item and its 2 translations and its 2 aliases come back."
        );

        let undone = site.undo_clean(published).await;
        assert_eq!(stages_of_words(db, page).await, [LIVE_STAGE_ID]);
        assert_eq!(words_of(db, page).await, before);
        assert_eq!(waits().await, Some(draft), "the draft waits again");
        assert_eq!(addresses().await, had);

        // And round again: the undo of the undo, and its undo.
        let again = site.undo_clean(undone).await;
        assert_eq!(words_of(db, page).await, json!([]));
        site.undo_clean(again).await;
        assert_eq!(words_of(db, page).await, before);
    });
}

/// A link that a publish deletes, by itself or with the page it leads to, comes back with
/// its translations when the publish is undone, every version of them.
#[test]
fn a_link_comes_back_with_its_translations() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let with_page = site.link(&format!("/item/{page}"), "Page").await;
        // An address no other run has in the main menu: a publish refuses one that is taken.
        let apart = format!("https://example.org/{}", Uuid::now_v7());
        let apart = site.link(&apart, "Our partner").await;
        for item in [page, with_page, apart] {
            site.words(item, "it", None).await;
            site.words(item, "he", None).await;
        }
        let words = async || {
            let (page, link) = (words_of(db, page).await, words_of(db, with_page).await);
            (page, link, words_of(db, apart).await)
        };
        let before = words().await;
        assert_eq!(before.1.as_array().unwrap().len(), 2);

        let stage = site.stage().await;
        site.delete_on(stage, page, now() + 60).await;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ($1, 'menu_link', $2, $3)",
        )
        .bind(stage)
        .bind(apart.to_string())
        .bind(now() + 60)
        .execute(db)
        .await
        .expect("record the link's deletion");
        let published = site.publish(stage).await;
        let none = || json!([]);
        assert_eq!(words().await, (none(), none(), none()));

        let undone = site.undo_clean(published).await;
        assert_eq!(words().await, before);
        for link in [with_page, apart] {
            assert_eq!(stages_of_words(db, link).await, [LIVE_STAGE_ID]);
        }
        // And round again.
        let again = site.undo_clean(undone).await;
        assert_eq!(words().await, (none(), none(), none()));
        site.undo_clean(again).await;
        assert_eq!(words().await, before);
    });
}

/// A draft that waits is not an old version, however long it has waited: the undo
/// of a deletion brings it back past its kept time, for the item and for its
/// translation, as the retention sweep leaves it. A past version that old stays
/// gone.
#[test]
fn an_undone_deletion_keeps_a_draft_older_than_its_kept_time() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let italian = site.words(page, "it", None).await;
        // Kept for a day, and made in 1970.
        let mut drafts = Vec::new();
        for id in [page, italian] {
            for (title, at, status) in [("Past", 200, 1), ("Now", 300, 1), ("Draft", 400, 0)] {
                let version = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                     created, log, moderation_state, retention_days) \
                     SELECT $1, id, author_id, $3, $4, '{}', $5, $3, \
                            CASE WHEN $4 = 1 THEN 'published' ELSE 'draft' END, 1 \
                     FROM item WHERE id = $2",
                )
                .bind(version)
                .bind(id)
                .bind(title)
                .bind(status)
                .bind(i64::from(at))
                .execute(db)
                .await
                .unwrap();
                if status == 1 {
                    sqlx::query(
                        "UPDATE item SET current_revision_id = $1, title = $3 WHERE id = $2",
                    )
                    .bind(version)
                    .bind(id)
                    .bind(title)
                    .execute(db)
                    .await
                    .unwrap();
                } else {
                    drafts.push(version);
                }
            }
        }
        let waiting = async |id: Uuid| {
            let latest = Item::latest_revision(db, id).await.unwrap();
            latest.map(|revision| revision.id)
        };
        assert_eq!(
            versions(db, page).await,
            ["Page", "Past", "Now", "Draft"],
            "the first has no kept time"
        );

        let deletion = site.publish_deletion(page).await;
        assert_eq!(versions(db, page).await, Vec::<String>::new());
        site.undo_clean(deletion).await;
        assert_eq!(versions(db, page).await, ["Page", "Now", "Draft"]);
        assert_eq!(waiting(page).await, Some(drafts[0]));
        assert_eq!(
            versions(db, italian).await,
            ["it, first", "it, second", "Now", "Draft"]
        );
        assert_eq!(waiting(italian).await, Some(drafts[1]));
    });
}

/// A record made before translations were items says nothing of them, and is
/// undone as it always was.
#[test]
fn a_record_from_before_is_undone_as_before() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let deleted = site.item(LIVE_STAGE_ID, "Deleted").await;
        let deletion = site.publish_deletion(deleted).await;
        let stage = site.stage().await;
        let made = site.item(stage, "Made").await;
        let making = site.publish(stage).await;
        // As the release before wrote them.
        sqlx::query(
            "UPDATE stage_publish SET undo = (SELECT jsonb_agg(jsonb_set(e, '{before}', \
             (e -> 'before') - 'translation_items' - 'after_translations')) \
             FROM jsonb_array_elements(undo) e) WHERE id = ANY($1)",
        )
        .bind([deletion, making])
        .execute(db)
        .await
        .unwrap();
        site.undo_clean(deletion).await;
        assert_eq!(stage_of(db, deleted).await, Some(LIVE_STAGE_ID));

        // Of an item it made it does not know the translations: one that is
        // there now is not deleted without being asked about.
        let words = site.words(made, "it", None).await;
        let review = site.undo_review(making, &[]).await;
        assert_eq!(conflicts(&review), live_modified(made));
        site.undo(making, &[]).await;
        assert_eq!(stage_of(db, words).await, Some(LIVE_STAGE_ID));
    });
}

/// A record made while translations were rows of a table holds those rows. Its
/// undo makes items of them, with the words, the times and the mark of a
/// machine draft, and the undo of that undo takes them away again.
#[test]
fn a_record_that_holds_rows_brings_the_words_back() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let item = site.item(LIVE_STAGE_ID, "Deleted").await;
        let deletion = site.publish_deletion(item).await;
        let rows = json!([
            { "item_id": item, "language": "it", "title": "Cancellato",
              "fields": { "note": "parole" }, "created": 5, "changed": 9, "machine_draft": true,
              "tenant_id": Uuid::now_v7() },
            { "item_id": item, "language": "he", "title": "", "fields": {},
              "created": 5, "changed": 6 }
        ]);
        sqlx::query(
            "UPDATE stage_publish SET undo = (SELECT jsonb_agg(jsonb_set(e, '{before}', \
             (e -> 'before') - 'translation_items' - 'after_translations' \
             || jsonb_build_object('translations', $2::jsonb))) \
             FROM jsonb_array_elements(undo) e) WHERE id = $1",
        )
        .bind(deletion)
        .bind(&rows)
        .execute(db)
        .await
        .unwrap();
        let undone = site.undo_clean(deletion).await;
        let back: Vec<(String, String, Value, i64, i64, bool)> = sqlx::query_as(
            "SELECT language, title, fields, created, changed, machine_draft \
             FROM item_translation WHERE item_id = $1 ORDER BY language DESC",
        )
        .bind(item)
        .fetch_all(db)
        .await
        .unwrap();
        let it = (
            "it".to_string(),
            "Cancellato".to_string(),
            json!({ "note": "parole" }),
        );
        assert_eq!(
            back,
            [
                (it.0, it.1, it.2, 5, 9, true),
                ("he".to_string(), String::new(), json!({}), 5, 6, false)
            ]
        );
        site.undo_clean(undone).await;
        assert_eq!(words_of(db, item).await, json!([]), "deleted once more");
    });
}

// =============================================================================
// Conflicts
// =============================================================================

/// A translation added or saved on Live after a publish made its original is a
/// conflict of the undo that would delete them. Skip keeps the words; Overwrite
/// deletes them, and the undo of that brings back the version saved last. A
/// translation taken away since is no conflict: nothing is lost.
#[test]
fn a_translation_changed_since_is_a_conflict_of_the_deletion() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        for change in ["saved", "added", "removed"] {
            let stage = site.stage().await;
            let page = site.item(stage, "Page").await;
            let italian = site.words(page, "it", None).await;
            let published = site.publish(stage).await;
            match change {
                "saved" => save(db, italian, "it, third", None).await,
                "added" => drop(site.words(page, "he", None).await),
                _ => {
                    sqlx::query("DELETE FROM item WHERE id = $1")
                        .bind(italian)
                        .execute(db)
                        .await
                        .unwrap();
                }
            }
            let after = words_of(db, page).await;
            if change == "removed" {
                site.undo_clean(published).await;
                assert_eq!(stage_of(db, page).await, None);
                continue;
            }

            let review = site.undo_review(published, &[]).await;
            assert_eq!(conflicts(&review), live_modified(page), "{change}");
            let loses = review["conflicts"][0]["overwrite_loses"].as_str().unwrap();
            let named = if change == "saved" {
                "\u{201c}it, third\u{201d} (it)"
            } else {
                "\u{201c}he, second\u{201d} (he)"
            };
            assert!(loses.contains(named), "{loses}");
            // The status an item page shows agrees with the review.
            let status = site
                .stages()
                .item_stage_status(&[page], &editor())
                .await
                .unwrap();
            let status = serde_json::to_value(status.of(page)).unwrap();
            assert_eq!(status[0]["conflicts"], json!(["live_modified"]), "{change}");

            // Skipped, the page and its words stay.
            let skipped = site.undo_review(published, &[]).await;
            assert_eq!(skipped["counts"]["held_back"], 1);
            let overwrite = [format!("item:{page}")];
            let undone = site.undo(published, &overwrite).await;
            assert_eq!(words_of(db, page).await, json!([]), "overwritten");
            site.undo_clean(undone).await;
            assert_eq!(words_of(db, page).await, after, "{change}: every version");
        }
    });
}

/// The same for a link of a menu that a publish made: the undo that would delete it asks
/// when words were written or saved on Live since. So it does for a record made before it
/// kept the words, which cannot tell: Overwrite gets past that.
#[test]
fn words_of_a_link_changed_since_are_a_conflict_of_its_deletion() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        for change in ["nothing", "removed", "added", "saved", "an older record"] {
            let stage = site.stage().await;
            let path = format!("https://example.org/{}", Uuid::now_v7());
            let link = site.link_on(stage, &path, "Barn").await;
            let italian = match change {
                "added" => None,
                _ => Some(site.words(link, "it", None).await),
            };
            let published = site.publish(stage).await;
            match change {
                "nothing" => {}
                "removed" => {
                    sqlx::query("DELETE FROM item WHERE id = $1")
                        .bind(italian)
                        .execute(db)
                        .await
                        .unwrap();
                }
                "added" => drop(site.words(link, "he", None).await),
                "saved" => save(db, italian.unwrap(), "it, third", None).await,
                _ => {
                    sqlx::query(
                        "UPDATE stage_publish SET undo = (SELECT jsonb_agg(jsonb_set(e, \
                         '{before,version}', to_jsonb(split_part(e #>> '{before,version}', ' ', 1)))) \
                         FROM jsonb_array_elements(undo) e) WHERE id = $1",
                    )
                    .bind(published)
                    .execute(db)
                    .await
                    .unwrap();
                }
            }
            let after = words_of(db, link).await;
            if matches!(change, "nothing" | "removed") {
                site.undo_clean(published).await;
                assert_eq!(stage_of(db, link).await, None, "{change}");
                continue;
            }

            let review = site.undo_review(published, &[]).await;
            let key = format!("menu_link:{link}");
            let conflict = ("live_modified".to_string(), key.clone());
            assert_eq!(conflicts(&review), [conflict], "{change}");
            assert_eq!(
                review["conflicts"][0]["overwrite_loses"],
                "Overwrite deletes the Live \u{201c}Menu link: Barn\u{201d} with its translations as they are now.",
                "{change}"
            );
            // Skipped, the link and its words stay.
            assert_eq!(review["counts"]["held_back"], 1, "{change}");
            let undone = site.undo(published, &[key]).await;
            assert_eq!(words_of(db, link).await, json!([]), "overwritten");
            site.undo_clean(undone).await;
            assert_eq!(words_of(db, link).await, after, "{change}: every version");
        }
    });
}

/// What Overwrite would lose is all named: the translation when only it
/// changed, and the edit of the original beside it when both did, by the
/// review and by the status an item page shows. A publish sets when its items
/// changed, which is no edit.
#[test]
fn a_conflict_names_the_edit_of_the_original_and_the_translation() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        // By version, as an undo deletes, and by time, as an editor does.
        for by_version in [true, false] {
            for both in [false, true] {
                let stage = site.stage().await;
                let (page, review) = if by_version {
                    let page = site.item(stage, "Page").await;
                    let words = site.words(page, "it", None).await;
                    let published = site.publish(stage).await;
                    save(db, words, "it, third", None).await;
                    if both {
                        save(db, page, "Page, edited", None).await;
                    }
                    let review = site.undo_review(published, &[]).await;
                    (page, review)
                } else {
                    let page = site.item(LIVE_STAGE_ID, "Page").await;
                    let words = site.words(page, "it", None).await;
                    site.delete_on(stage, page, 1_000).await;
                    let changed: &[Uuid] = if both { &[words, page] } else { &[words] };
                    save(db, words, "it, third", None).await;
                    sqlx::query("UPDATE item SET changed = 2000 WHERE id = ANY($1)")
                        .bind(changed)
                        .execute(db)
                        .await
                        .unwrap();
                    let review = site
                        .stages()
                        .review(stage, &editor(), &resolution_from(&[], false))
                        .await
                        .unwrap();
                    (page, serde_json::to_value(review).unwrap())
                };
                let what = format!("by version: {by_version}, both: {both}");
                assert_eq!(conflicts(&review), live_modified(page), "{what}");
                let conflict = &review["conflicts"][0];
                let loses = conflict["overwrite_loses"].as_str().unwrap();
                assert!(
                    loses.contains("\u{201c}it, third\u{201d} (it)"),
                    "{what}: {loses}"
                );
                assert_eq!(loses.contains("the Live edit"), both, "{what}: {loses}");
                assert_eq!(
                    conflict["live_changed_by"].is_string(),
                    both,
                    "{what}: the author of the original's edit, not of the translation"
                );
                let status = site
                    .stages()
                    .item_stage_status(&[page], &editor())
                    .await
                    .unwrap();
                let status = serde_json::to_value(status.of(page)).unwrap();
                assert_eq!(
                    status[0]["live_changed"]["by"].is_string(),
                    both,
                    "{what}: {status}"
                );
            }
        }
    });
}

/// A deletion with no revision to go by is compared by time, its item's
/// translations as the item is.
#[test]
fn a_translation_saved_after_a_plain_deletion_is_a_conflict() {
    run_test(async {
        let site = Site::new().await;
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let words = site.words(page, "it", None).await;
        let stage = site.stage().await;
        site.delete_on(stage, page, 1_000).await;
        let found = async || {
            let review = site
                .stages()
                .review(stage, &editor(), &resolution_from(&[], false))
                .await
                .unwrap();
            conflicts(&serde_json::to_value(review).unwrap())
        };
        assert_eq!(found().await, [], "both are older than the deletion");
        sqlx::query("UPDATE item SET changed = 1000 WHERE id = $1")
            .bind(words)
            .execute(site.db())
            .await
            .unwrap();
        assert_eq!(found().await, live_modified(page));
        site.publish(stage).await;
        assert_eq!(stage_of(site.db(), words).await, Some(LIVE_STAGE_ID));
    });
}

/// Another stage's version of a translation is a change to the item this stage
/// deletes; one of another item's is not.
#[test]
fn a_translation_pending_on_another_stage_is_a_conflict_of_the_deletion() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let (stage, other) = (site.stage().await, site.stage().await);
        let pages = [
            site.item(LIVE_STAGE_ID, "Page").await,
            site.item(LIVE_STAGE_ID, "Another page").await,
        ];
        let words = site.words(pages[0], "it", None).await;
        for page in pages {
            site.delete_on(stage, page, now() + 60).await;
        }
        sqlx::query(
            "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, \
             staged_by, staged_at) SELECT $1, id, current_revision_id, current_revision_id, $3, 5 \
             FROM item WHERE id = $2",
        )
        .bind(other)
        .bind(words)
        .bind(NOBODY)
        .execute(db)
        .await
        .unwrap();
        let review = site
            .stages()
            .review(stage, &editor(), &resolution_from(&[], false))
            .await
            .unwrap();
        let expected = vec![("cross_stage".to_string(), format!("item:{}", pages[0]))];
        assert_eq!(conflicts(&serde_json::to_value(review).unwrap()), expected);
        let status = site
            .stages()
            .item_stage_status(&pages, &editor())
            .await
            .unwrap();
        let of = |page| serde_json::to_value(status.of(page)).unwrap();
        assert_eq!(of(pages[0])[0]["other_stages"], json!([other]));
        assert_eq!(of(pages[1])[0]["conflicts"], json!([]));
    });
}

// =============================================================================
// Nothing by halves
// =============================================================================

/// A publish that fails after it moved the item leaves the item and its
/// translations on the stage, every version there.
#[test]
fn a_publish_that_fails_halfway_leaves_the_translations_where_they_were() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let stage = site.stage().await;
        let page = site.item(stage, "Page").await;
        site.words(page, "it", None).await;
        let before = words_of(db, page).await;
        // The same address on Live and on the stage: the dependents phase,
        // which comes after the items, breaks on it.
        let alias = format!("/bg167c2-taken-{}", suffix());
        for (on, source) in [
            (LIVE_STAGE_ID, "/contact".to_string()),
            (stage, format!("/item/{page}")),
        ] {
            sqlx::query(
                "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
                 VALUES ($1, $2, $3, 'en', $4, 1)",
            )
            .bind(Uuid::now_v7())
            .bind(source)
            .bind(&alias)
            .bind(on)
            .execute(db)
            .await
            .unwrap();
        }
        let (pool, owned) = (db.clone(), alias.clone());
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                .bind(&owned)
                .execute(&pool)
                .await
                .expect("clean up");
        });
        let result = site.stages().publish(stage).await.unwrap();
        assert!(!result.success, "{result:?}");
        assert_eq!(stage_of(db, page).await, Some(stage));
        assert_eq!(stages_of_words(db, page).await, [stage]);
        assert_eq!(words_of(db, page).await, before);
    });
}

/// An undo that cannot put every translation back puts nothing back and says
/// why: the site no longer has the language, or the translation's row is there
/// again. Once that is mended, the same undo brings every word back.
#[test]
fn an_undo_that_cannot_bring_every_word_back_changes_nothing() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let gone = site.language().await;
        site.words(page, &gone, None).await;
        let italian = site.words(page, "it", None).await;
        let before = words_of(db, page).await;
        let published = site.publish_deletion(page).await;

        let refusal = async || {
            let error = site
                .stages()
                .prepare_undo(published, &editor())
                .await
                .expect_err("it cannot be undone")
                .to_string();
            assert_eq!(stage_of(db, page).await, None, "nothing came back");
            assert_eq!(words_of(db, page).await, json!([]));
            error
        };
        sqlx::query("DELETE FROM language WHERE id = $1")
            .bind(&gone)
            .execute(db)
            .await
            .unwrap();
        let said = refusal().await;
        assert!(said.contains(&gone) && said.contains("Page"), "{said}");
        add_language(db, &gone).await;

        insert(
            db,
            italian,
            &site.page,
            None,
            "en",
            LIVE_STAGE_ID,
            "Taken",
            None,
        )
        .await;
        let said = refusal().await;
        assert!(said.contains("exists again"), "{said}");
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(italian)
            .execute(db)
            .await
            .unwrap();

        site.undo_clean(published).await;
        assert_eq!(words_of(db, page).await, before);
    });
}

/// A discard of a new item takes its translations, says so, and is refused when
/// one was added after it was looked at.
#[test]
fn a_discard_names_the_translations_it_takes() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let stage = site.stage().await;
        let page = site.item(stage, "Page").await;
        site.words(page, "it", None).await;
        let key = format!("item:{page}");
        let review = site
            .stages()
            .review(stage, &editor(), &resolution_from(&[], false))
            .await
            .unwrap();
        let preview = site.stages().discard_preview(stage, &key).await.unwrap();
        assert_eq!(
            trovato_kernel::stage::groups::describe_discard(&review, &key, &preview),
            ["The translation \u{201c}it, second\u{201d} (it)"]
        );
        site.words(page, "he", None).await;
        let error = site
            .stages()
            .discard_expecting(stage, &editor(), &key, Some(&preview))
            .await
            .expect_err("a language was added");
        assert!(error.is::<DiscardChanged>(), "{error:#}");
        assert_eq!(words_of(db, page).await.as_array().unwrap().len(), 2);
        site.stages().discard(stage, &editor(), &key).await.unwrap();
        assert_eq!(words_of(db, page).await, json!([]));
    });
}

/// A discard removes what its preview showed, and nothing said later: an edit
/// of the staged item, or of a translation that goes with it, since the preview
/// is refused. A preview from before that names no versions is taken as it was.
#[test]
fn a_discard_refuses_words_saved_since_its_preview() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let stage = site.stage().await;
        let page = site.item(stage, "Page").await;
        let words = site.words(page, "it", None).await;
        let key = format!("item:{page}");
        for (edited, title) in [(words, "it, third"), (page, "Page, edited")] {
            let preview = site.stages().discard_preview(stage, &key).await.unwrap();
            save(db, edited, title, None).await;
            let error = site
                .stages()
                .discard_expecting(stage, &editor(), &key, Some(&preview))
                .await
                .expect_err(title);
            assert!(error.is::<DiscardChanged>(), "{title}: {error:#}");
            assert_eq!(stage_of(db, words).await, Some(stage), "nothing removed");
        }
        // As a client of the release before sends it.
        let preview = site.stages().discard_preview(stage, &key).await.unwrap();
        let mut older = serde_json::to_value(preview).unwrap();
        older.as_object_mut().unwrap().remove("versions");
        let older = serde_json::from_value(older).unwrap();
        save(db, page, "Page, edited again", None).await;
        site.stages()
            .discard_expecting(stage, &editor(), &key, Some(&older))
            .await
            .expect("a preview that names no version");
        assert_eq!(stage_of(db, words).await, None);
    });
}

// =============================================================================
// Two people at once
// =============================================================================

/// A translation is being saved while its original is moved: the move waits,
/// and takes the version just saved.
#[test]
fn a_move_waits_for_a_translation_being_saved() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let words = site.words(page, "it", None).await;
        let stage = site.stage().await;
        let saving = Saving::start(db, words).await;
        let pool = db.clone();
        let moving =
            tokio::spawn(async move { Item::update(&pool, page, NOBODY, move_to(stage)).await });
        until_blocked(db, saving.pid).await;
        saving.finish("it, third").await;
        moving.await.unwrap().expect("no deadlock").unwrap();
        assert_eq!(stage_of(db, words).await, Some(stage));
        assert_eq!(
            versions(db, words).await,
            ["it, first", "it, second", "it, third"]
        );
    });
}

/// A translation is being saved while its original is deleted: the delete waits
/// and takes it, and a save that comes after finds no translation.
#[test]
fn a_delete_waits_for_a_translation_being_saved() {
    run_test(async {
        let site = Site::new().await;
        let (db, items) = (site.db(), site.app.state.items());
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let words = site.words(page, "it", None).await;
        items.load(words).await.unwrap().expect("in the cache");
        let saving = Saving::start(db, words).await;
        let deleting = tokio::spawn(async move { items.delete(page, &editor()).await });
        until_blocked(db, saving.pid).await;
        saving.finish("it, third").await;
        assert!(deleting.await.unwrap().expect("no deadlock"));
        assert_eq!(stage_of(db, words).await, None);
        assert!(versions(db, words).await.is_empty());
        assert!(
            items.load(words).await.unwrap().is_none(),
            "this server keeps no copy of it"
        );
        let late = Item::update(db, words, NOBODY, move_to(LIVE_STAGE_ID)).await;
        assert!(late.unwrap().is_none(), "nothing to save");
    });
}

/// A translation is saved while a publish that would delete its original runs:
/// the publish waits, sees the new version, and is refused as reviewed before
/// it. Nothing is deleted.
#[test]
fn a_publish_that_deletes_sees_a_translation_saved_meanwhile() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let words = site.words(page, "it", None).await;
        let stage = site.stage().await;
        site.delete_on(stage, page, now() + 60).await;
        let overwrite = ConflictResolution::OverwriteAll;
        let review = site
            .stages()
            .review(stage, &editor(), &overwrite)
            .await
            .unwrap();
        let saving = Saving::start(db, words).await;
        let service = Arc::clone(site.stages());
        let publishing = tokio::spawn(async move {
            service
                .publish_reviewed(stage, &editor(), &overwrite, &review.fingerprint)
                .await
        });
        until_blocked(db, saving.pid).await;
        saving.finish("it, third").await;
        let error = publishing.await.unwrap().expect_err("it is stale");
        assert!(error.is::<StaleReview>(), "{error:#}");
        assert_eq!(
            versions(db, words).await,
            ["it, first", "it, second", "it, third"]
        );
        assert_eq!(stage_of(db, words).await, Some(LIVE_STAGE_ID));
    });
}

/// The same for an undo that would delete what its publish made.
#[test]
fn an_undo_that_deletes_sees_a_translation_saved_meanwhile() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let stage = site.stage().await;
        let page = site.item(stage, "Page").await;
        let words = site.words(page, "it", None).await;
        let published = site.publish(stage).await;
        let review = site.undo_review(published, &[]).await;
        assert_eq!(review["conflicts"], json!([]));
        let saving = Saving::start(db, words).await;
        let service = Arc::clone(site.stages());
        let undoing = tokio::spawn(async move {
            service
                .undo(
                    published,
                    &editor(),
                    &resolution_from(&[], false),
                    review["fingerprint"].as_str().unwrap(),
                )
                .await
        });
        until_blocked(db, saving.pid).await;
        saving.finish("it, third").await;
        let error = undoing.await.unwrap().expect_err("it is stale");
        assert!(error.is::<StaleReview>(), "{error:#}");
        assert_eq!(
            versions(db, words).await,
            ["it, first", "it, second", "it, third"]
        );
    });
}

/// And for the words of a link that it would delete.
#[test]
fn an_undo_that_deletes_a_link_sees_its_words_saved_meanwhile() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let stage = site.stage().await;
        let path = format!("https://example.org/{}", Uuid::now_v7());
        let link = site.link_on(stage, &path, "Barn").await;
        let words = site.words(link, "it", None).await;
        let published = site.publish(stage).await;
        let review = site.undo_review(published, &[]).await;
        assert_eq!(review["conflicts"], json!([]));
        let saving = Saving::start(db, words).await;
        let service = Arc::clone(site.stages());
        let undoing = tokio::spawn(async move {
            service
                .undo(
                    published,
                    &editor(),
                    &resolution_from(&[], false),
                    review["fingerprint"].as_str().unwrap(),
                )
                .await
        });
        until_blocked(db, saving.pid).await;
        saving.finish("it, third").await;
        let error = undoing.await.unwrap().expect_err("it is stale");
        assert!(error.is::<StaleReview>(), "{error:#}");
        assert_eq!(
            versions(db, words).await,
            ["it, first", "it, second", "it, third"]
        );
    });
}

/// A translation that is added while its original moves waits for the move, and
/// is refused beside an item that is on another stage by then: never left
/// behind on the wrong one.
#[test]
fn a_translation_added_during_a_move_is_not_left_behind() {
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let page = site.item(LIVE_STAGE_ID, "Page").await;
        let stage = site.stage().await;
        let mut moving = db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(page)
            .execute(&mut *moving)
            .await
            .unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *moving)
            .await
            .unwrap();
        let pool = db.clone();
        let adding = tokio::spawn(async move {
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, language, host_id) \
                 VALUES ($1, 'translation', 'late', 1, $2, 1, 1, $3, '{}', 'it', $4)",
            )
            .bind(Uuid::now_v7())
            .bind(NOBODY)
            .bind(LIVE_STAGE_ID)
            .bind(page)
            .execute(&pool)
            .await
        });
        until_blocked(db, pid).await;
        trovato_kernel::stage::move_dependents(&mut moving, LIVE_STAGE_ID, stage, Some(page))
            .await
            .unwrap();
        sqlx::query("UPDATE item SET stage_id = $1 WHERE id = $2")
            .bind(stage)
            .bind(page)
            .execute(&mut *moving)
            .await
            .unwrap();
        moving.commit().await.unwrap();
        let refused = adding.await.unwrap().expect_err("the page is elsewhere");
        assert_eq!(
            refused.as_database_error().and_then(|e| e.constraint()),
            Some("item_translation_is_beside")
        );
        assert_eq!(words_of(db, page).await, json!([]));
    });
}

// =============================================================================
// What reads a translation by its original
// =============================================================================

/// Group rules answer for a translation as for its original: a translation is
/// in no group, so without that a private group's words would be open.
#[test]
fn groups_answer_for_a_translation_as_for_its_original() {
    use trovato_kernel::group::{GroupContentType, GroupType, GroupVisibility};
    run_test(async {
        let site = Site::new().await;
        let (app, db) = (site.app, site.db());
        let club = format!("bg167c2_club_{}", suffix());
        app.cleanup_content_type_on_exit(&club);
        let (pool, owned) = (db.clone(), club.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM group_type WHERE machine_name = $1",
            ] {
                sqlx::query(sql)
                    .bind(&owned)
                    .execute(&pool)
                    .await
                    .expect("clean up");
            }
            shared_app()
                .await
                .state
                .items()
                .group_rules()
                .reload()
                .await
                .ok();
        });
        app.state
            .content_types()
            .replace(&club, &club, None, json!({ "fields": [] }))
            .await
            .expect("the club's type");
        let mut group_type = GroupType::new(&club, "BG167 club", GroupVisibility::Private);
        group_type.content_types = vec![GroupContentType {
            item_type: site.page.clone(),
            cardinality: 1,
        }];
        let groups = app.state.groups();
        groups.save_type(&group_type).await.expect("the group type");
        let group = groups
            .create_group(&club, "A private club", 1, &editor())
            .await
            .expect("a club")
            .id;
        let (inside, outside) = (
            site.item(LIVE_STAGE_ID, "Inside").await,
            site.item(LIVE_STAGE_ID, "Outside").await,
        );
        groups
            .add_content(group, inside)
            .await
            .expect("put it in the club");
        let items = app.state.items();
        let stranger =
            UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        for (page, open) in [(inside, false), (outside, true)] {
            let words = site.words(page, "it", None).await;
            let page = items.load(page).await.unwrap().unwrap();
            let words = items.load(words).await.unwrap().unwrap();
            for (user, allowed) in [(&stranger, open), (&editor(), true)] {
                let of_page = items.groups_allow(&page, "view", user).await.unwrap();
                assert_eq!(of_page, allowed, "{}", page.title);
                let of_words = items.groups_allow(&words, "view", user).await.unwrap();
                assert_eq!(of_words, of_page, "the translation of {}", page.title);
            }
        }
    });
}

/// `trovato references rebuild` keeps what a translation refers to: its fields
/// are read by its original's type, its own having none.
#[test]
fn a_rebuild_keeps_the_references_of_a_translation() {
    use common::own_site::{host_app, own_site};
    run_test(async {
        let db = &host_app().db;
        let own = own_site("bg167c2-refs").await;
        let page = format!("bg167c2_{}", suffix());
        let (pool, owned) = (db.clone(), page.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                sqlx::query(sql)
                    .bind(&owned)
                    .execute(&pool)
                    .await
                    .expect("clean up");
            }
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) VALUES ($1, $1, 'core', $2)",
        )
        .bind(&page)
        .bind(json!({ "fields": [{ "field_name": "field_ref",
            "field_type": { "RecordReference": page }, "label": "Ref" }] }))
        .execute(db)
        .await
        .unwrap();
        let mut ids = Vec::new();
        for (item_type, language, host) in [
            (page.as_str(), "en", None),
            (page.as_str(), "en", None),
            ("translation", "it", Some(1)),
        ] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, language, host_id, tenant_id) \
                 VALUES ($1, $2, 'one', 1, $3, 1, 1, $4, $5, $6, $7, $8)",
            )
            .bind(id)
            .bind(item_type)
            .bind(NOBODY)
            .bind(LIVE_STAGE_ID)
            .bind(fields(host.map(|_: usize| ids[0])))
            .bind(language)
            .bind(host.map(|n: usize| ids[n]))
            .bind(own.tenant)
            .execute(db)
            .await
            .unwrap();
            ids.push(id);
        }
        let done = trovato_kernel::content::references::rebuild(db, own.tenant)
            .await
            .unwrap();
        assert!(done.items >= 3);
        let found: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT target_id, field FROM item_reference WHERE source_id = $1")
                .bind(ids[2])
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(found, [(ids[0], "field_ref".to_string())]);
    });
}

/// Whoever locks several items takes an original before a translation, and
/// translations by id: while one waits for the first row, it holds none of the
/// others, so whoever has that row can go on to the rest. The translations here
/// have the lower ids, which an order by id alone takes first.
#[test]
fn whoever_locks_several_items_waits_before_it_holds_a_translation() {
    use common::own_site::{host_app, own_site};
    use trovato_kernel::aggregate::{self, MEDIA_PUBLIC_USES, TAGGED};
    use trovato_kernel::content::references;
    run_test(async {
        let db = &host_app().db;
        let own = own_site("bg167c2-locks").await;
        let mark = suffix();
        let page = format!("bg167c2_{mark}");
        let (pool, owned) = (db.clone(), page.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                sqlx::query(sql)
                    .bind(&owned)
                    .execute(&pool)
                    .await
                    .expect("clean up");
            }
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) \
             VALUES ($1, $1, 'core', '{\"fields\": []}')",
        )
        .bind(&page)
        .execute(db)
        .await
        .unwrap();
        let from = format!("https://{mark}.example");
        let mut ids: Vec<Uuid> = (0..3).map(|_| Uuid::now_v7()).collect();
        ids.sort();
        let [low, high, original] = ids[..] else {
            unreachable!("three ids")
        };
        // The translation with the higher id is stored first.
        for (id, language) in [(original, "en"), (high, "he"), (low, "it")] {
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, language, host_id, tenant_id) \
                 VALUES ($1, $2, 'one', 1, $3, 1, 1, $4, $5, $6, $7, $8)",
            )
            .bind(id)
            .bind(if id == original { &page } else { "translation" })
            .bind(NOBODY)
            .bind(LIVE_STAGE_ID)
            .bind(json!({ "field_link": format!("{from}/a") }))
            .bind(language)
            .bind((id != original).then_some(original))
            .bind(own.tenant)
            .execute(db)
            .await
            .unwrap();
            // What the rebuild of the uses of media looks for.
            sqlx::query(
                "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                 source_live_published, tenant_id) VALUES ($1, $2, 'field_ref', $3, TRUE, $4)",
            )
            .bind(original)
            .bind(id)
            .bind(LIVE_STAGE_ID)
            .bind(own.tenant)
            .execute(db)
            .await
            .unwrap();
        }
        let tenant = own.tenant;
        let mut out_of_order: Vec<String> = Vec::new();
        for (what, held) in [
            ("tags", original),
            ("media", original),
            ("references", original),
            ("rewrite", original),
            // The delete of the original, which takes them all.
            ("delete", low),
        ] {
            let mut holder = db.begin().await.unwrap();
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
                .bind(held)
                .execute(&mut *holder)
                .await
                .unwrap();
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *holder)
                .await
                .unwrap();
            let (pool, from) = (db.clone(), from.clone());
            let working = tokio::spawn(async move {
                match what {
                    "tags" => aggregate::rebuild(&pool, Some(TAGGED), Some(tenant))
                        .await
                        .map(drop),
                    "media" => aggregate::rebuild(&pool, Some(MEDIA_PUBLIC_USES), Some(tenant))
                        .await
                        .map(drop),
                    "references" => references::rebuild(&pool, tenant).await.map(drop),
                    "rewrite" => trovato_kernel::services::domain_rewrite::run(
                        &pool,
                        &from,
                        "https://moved.example",
                        true,
                    )
                    .await
                    .map(drop),
                    _ => Item::delete(&pool, original).await.map(drop),
                }
            });
            until_blocked(db, pid).await;
            // The holder goes on to the other rows, as a delete does.
            let others: Vec<Uuid> = ids
                .iter()
                .copied()
                .filter(|id| *id != held && (what != "delete" || *id != original))
                .collect();
            if let Err(e) = sqlx::query("SELECT 1 FROM item WHERE id = ANY($1) FOR UPDATE NOWAIT")
                .bind(&others)
                .execute(&mut *holder)
                .await
            {
                out_of_order.push(format!("{what}: {e}"));
            }
            holder.rollback().await.unwrap();
            working
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{what}: {e:#}"));
        }
        assert_eq!(
            out_of_order,
            Vec::<String>::new(),
            "these hold a translation while they wait"
        );
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(left, 0, "the delete took them all");
    });
}

/// However many translations an item has, moving it, publishing it and
/// publishing its deletion send the same statements.
#[test]
fn the_number_of_translations_adds_no_statement() {
    use tracing_subscriber::layer::SubscriberExt;
    use trovato_kernel::telemetry::{RequestProfile, profile, query_listener::query_listener};
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(query_listener()),
        )
        .expect("this file installs the only subscriber");
    });
    run_test(async {
        let site = Site::new().await;
        let db = site.db();
        let mut languages = vec!["it".to_string(), "he".to_string()];
        for _ in 0..3 {
            languages.push(site.language().await);
        }
        let counted = async |work: &mut (dyn Future<Output = ()> + Send + Unpin)| {
            let request = Arc::new(RequestProfile::new(None, true));
            profile::scope(request.clone(), work).await;
            request.snapshot().statements.len()
        };
        let mut sent = Vec::new();
        for of in [&languages[..1], &languages[..]] {
            let stage = site.stage().await;
            let page = site.item(LIVE_STAGE_ID, "Page").await;
            for language in of {
                site.words(page, language, None).await;
            }
            let moving = counted(&mut Box::pin(async {
                Item::update(db, page, NOBODY, move_to(stage))
                    .await
                    .unwrap();
            }))
            .await;
            let publishing = counted(&mut Box::pin(async {
                site.publish(stage).await;
            }))
            .await;
            let deletion = site.stage().await;
            site.delete_on(deletion, page, now() + 60).await;
            let deleting = counted(&mut Box::pin(async {
                site.publish(deletion).await;
            }))
            .await;
            assert!(moving > 0 && publishing > 0 && deleting > 0);
            sent.push((moving, publishing, deleting));
        }
        assert_eq!(sent[0], sent[1], "one translation, and five");
    });
}
