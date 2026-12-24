#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The aggregate store (BG11 part 7): `item_aggregate` keeps counts by delta
//! in the same transaction as every item write, and its first consumer,
//! `tagged`, counts the published Live content items holding each tag.
//! `item_tag_index` is the ordered copy a tag page reads by cursor.
//!
//! These tests write through `ItemService`, a stage publish and `trovato
//! import`, and read the counts and index rows back with SQL. The rebuild
//! runs in process (with a barrier between its count and its write) and as
//! the binary, on a site of the test's own. The keyset plan is read on a
//! scratch database of its own, at production statistics.
//!
//! Every type, category and gather here is named `bg11p7_…`; each test
//! removes its items, tags, types, gathers and sites when it ends, and the
//! counts and index rows of its tags go with them.

mod common;

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use tower::ServiceExt;
use trovato_kernel::gather::types::GatherQuery;
use trovato_kernel::middleware::language::ResolvedLanguage;
use trovato_kernel::models::{Category, CreateCategory, CreateItem, CreateTag, Tag, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

// =============================================================================
// Fixture
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// `future` run as a request on `tenant`'s own host.
async fn on_site<F: std::future::Future>(tenant: Uuid, future: F) -> F::Output {
    tenant_scope::scope(
        Scope {
            tenant,
            network_host: false,
        },
        Box::pin(future),
    )
    .await
}

/// A vocabulary `bg11p7_<suffix>` on the current site, removed with its tags
/// when the test ends.
async fn vocabulary(app: &TestApp) -> String {
    let id = format!("bg11p7_{}", suffix());
    Category::create(
        &app.db,
        CreateCategory {
            id: id.clone(),
            label: "Aggregate test tags".to_string(),
            description: None,
            hierarchy: Some(0),
            weight: Some(0),
        },
    )
    .await
    .expect("create the vocabulary");
    let pool = app.db.clone();
    let category = id.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item_aggregate WHERE name = 'tagged' AND key IN \
             (SELECT id::text FROM category_tag WHERE category_id = $1)",
            "DELETE FROM category_tag WHERE category_id = $1",
            "DELETE FROM category WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&category).execute(&pool).await;
        }
    });
    id
}

/// A tag of `category` on the current site, with slug `slug`.
async fn tag(app: &TestApp, category: &str, slug: &str) -> Uuid {
    Tag::create(
        &app.db,
        CreateTag {
            category_id: category.to_string(),
            label: format!("Tag {slug}"),
            description: None,
            slug: Some(slug.to_string()),
            weight: Some(0),
            parent_ids: None,
        },
    )
    .await
    .expect("create the tag")
    .id
}

/// Delete every item of `item_type` (on every site), with what points at
/// them.
async fn delete_items_of(pool: &sqlx::PgPool, item_type: &str) {
    for sql in [
        "DELETE FROM url_alias WHERE source IN \
         (SELECT '/item/' || id::text FROM item WHERE type = $1)",
        "DELETE FROM stage_item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
        "DELETE FROM item WHERE type = $1",
    ] {
        let _ = sqlx::query(sql).bind(item_type).execute(pool).await;
    }
}

/// A content type `bg11p7_<suffix>` whose `field_tags` holds tags of
/// `category`, removed with its items when the test ends.
async fn post_type(app: &TestApp, category: &str) -> String {
    let name = format!("bg11p7_{}", suffix());
    app.cleanup_content_type_on_exit(&name);
    let pool = app.db.clone();
    let items = name.clone();
    defer_cleanup(move || async move { delete_items_of(&pool, &items).await });
    app.state
        .content_types()
        .replace(
            &name,
            &name,
            None,
            json!({ "fields": [
                { "field_name": "field_tags", "field_type": { "CategoryReference": category },
                  "label": "Tags", "cardinality": -1 }
            ] }),
        )
        .await
        .expect("register the type");
    name
}

/// The fields of a post holding `tags`: a list of tag ids, as a
/// `CategoryReference` field stores them.
fn tags_of(tags: &[Uuid]) -> Value {
    json!({ "field_tags": tags.iter().map(Uuid::to_string).collect::<Vec<_>>() })
}

fn new_post(item_type: &str, title: &str, tags: &[Uuid]) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: title.to_string(),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(tags_of(tags)),
        stage_id: None,
        language: Some("en".to_string()),
        log: None,
    }
}

fn no_change() -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

/// Create a post of `item_type` holding `tags` through `ItemService`.
async fn post(app: &TestApp, item_type: &str, tags: &[Uuid]) -> Uuid {
    app.state
        .items()
        .create(
            new_post(item_type, &format!("bg11p7 {}", suffix()), tags),
            &admin(),
        )
        .await
        .expect("create the post")
        .id
}

/// Rewrite the tags `id` holds.
async fn retag(app: &TestApp, id: Uuid, tags: &[Uuid]) {
    app.state
        .items()
        .update(
            id,
            UpdateItem {
                fields: Some(tags_of(tags)),
                ..no_change()
            },
            &admin(),
        )
        .await
        .expect("the update")
        .expect("the item");
}

async fn set_status(app: &TestApp, id: Uuid, status: i16) {
    app.state
        .items()
        .update(
            id,
            UpdateItem {
                status: Some(status),
                ..no_change()
            },
            &admin(),
        )
        .await
        .expect("the status update")
        .expect("the item");
}

/// The `tagged` count of `tag` as stored: no row is zero.
async fn tagged(app: &TestApp, tag: Uuid) -> i64 {
    trovato_kernel::aggregate::value(
        &app.db,
        trovato_kernel::aggregate::TAGGED,
        &tag.to_string(),
        trovato_kernel::aggregate::PUBLISHED,
    )
    .await
    .expect("read the count")
}

/// The items `item_tag_index` lists under `tag`, newest first.
async fn indexed(app: &TestApp, tag: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT item_id FROM item_tag_index WHERE tag_id = $1 \
         ORDER BY created DESC, item_id DESC",
    )
    .bind(tag)
    .fetch_all(&app.db)
    .await
    .expect("read the tag index")
}

/// A site of its own, removed when the test ends (after the items on it,
/// whose cleanup is registered later and so runs first).
async fn site(app: &TestApp, label: &str) -> (Uuid, String) {
    let machine = format!("bg11p7-{label}-{}", suffix());
    let tenant = trovato_kernel::models::tenant::Tenant::create(&app.db, &machine, &machine)
        .await
        .expect("create a site")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM stage_item_revision WHERE item_id IN \
             (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM item_aggregate WHERE name = 'tagged' AND key IN \
             (SELECT id::text FROM category_tag WHERE tenant_id = $1)",
            "DELETE FROM category_tag WHERE tenant_id = $1",
            "DELETE FROM category WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&pool).await;
        }
    });
    (tenant, machine)
}

/// A stage, removed with what is on it when the test ends.
async fn stage(app: &TestApp, prefix: &str) -> Uuid {
    let id = common::create_test_stage(app, prefix).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM menu_link WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

// =============================================================================
// Deltas
// =============================================================================

/// Tagging, untagging, unpublishing, publishing and deleting a post each move
/// `tagged` by one, and the tag index holds exactly the counted posts.
#[test]
fn each_write_moves_tagged_by_one() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("moves-{}", suffix())).await;
        let other = tag(app, &category, &format!("other-{}", suffix())).await;

        let a = post(app, &types, &[t]).await;
        assert_eq!(tagged(app, t).await, 1, "tagging a new post");
        let b = post(app, &types, &[]).await;
        assert_eq!(tagged(app, t).await, 1, "an untagged post counts nothing");
        retag(app, b, &[t, other]).await;
        assert_eq!(tagged(app, t).await, 2, "tagging an existing post");
        assert_eq!(tagged(app, other).await, 1);
        retag(app, b, &[other]).await;
        assert_eq!(tagged(app, t).await, 1, "untagging");
        retag(app, b, &[t, other]).await;
        assert_eq!(tagged(app, t).await, 2);

        set_status(app, a, 0).await;
        assert_eq!(tagged(app, t).await, 1, "unpublishing");
        assert_eq!(
            indexed(app, t).await,
            vec![b],
            "an unpublished post leaves the index"
        );
        set_status(app, a, 1).await;
        assert_eq!(tagged(app, t).await, 2, "publishing");

        assert!(app.state.items().delete(b, &admin()).await.expect("delete"));
        assert_eq!(tagged(app, t).await, 1, "deleting");
        assert_eq!(tagged(app, other).await, 0);
        assert_eq!(indexed(app, t).await, vec![a]);
    });
}

/// Twenty concurrent taggings of twenty posts end at twenty: no delta is
/// lost under contention on one row.
#[test]
fn twenty_concurrent_taggings_end_at_twenty() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("twenty-{}", suffix())).await;
        let mut posts = Vec::new();
        for _ in 0..20 {
            posts.push(post(app, &types, &[]).await);
        }
        let mut writes = tokio::task::JoinSet::new();
        for id in posts {
            let state = app.state.clone();
            writes.spawn(async move {
                state
                    .items()
                    .update(
                        id,
                        UpdateItem {
                            fields: Some(tags_of(&[t])),
                            ..no_change()
                        },
                        &admin(),
                    )
                    .await
            });
        }
        while let Some(write) = writes.join_next().await {
            write.unwrap().expect("the tagging").expect("the item");
        }
        assert_eq!(tagged(app, t).await, 20);
        assert_eq!(indexed(app, t).await.len(), 20);
    });
}

/// A post made in a stage counts once the stage is published, and so does a
/// tag a stage revision adds to a Live post.
#[test]
fn a_tagged_post_made_in_a_stage_counts_once_published() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("staged-{}", suffix())).await;
        let s = stage(app, "bg11p7s").await;

        let mut input = new_post(&types, "bg11p7 staged", &[t]);
        input.stage_id = Some(s);
        let fresh = app
            .state
            .items()
            .create(input, &admin())
            .await
            .expect("a new post in the stage")
            .id;
        let live = post(app, &types, &[]).await;
        app.state
            .items()
            .update_in_stage(
                live,
                UpdateItem {
                    fields: Some(tags_of(&[t])),
                    ..no_change()
                },
                s,
                &admin(),
            )
            .await
            .expect("the stage save")
            .expect("the item");
        assert_eq!(tagged(app, t).await, 0, "nothing in a stage counts");
        assert!(indexed(app, t).await.is_empty());

        let result = app.stage().publish(s).await.expect("publish");
        assert!(result.success, "{result:?}");
        assert_eq!(tagged(app, t).await, 2, "the publish counts both");
        let mut listed = indexed(app, t).await;
        listed.sort();
        let mut expected = vec![fresh, live];
        expected.sort();
        assert_eq!(listed, expected);
    });
}

/// A post brought in by `trovato import` counts.
#[test]
fn a_post_brought_in_by_trovato_import_counts() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("import-{}", suffix())).await;
        let id = Uuid::now_v7();
        let line = json!({
            "type": "item", "id": id, "item_type": types, "title": "bg11p7 imported",
            "author_id": Uuid::nil(), "created": 1_388_534_400_i64, "changed": 1_388_534_400_i64,
            "status": 1, "fields": tags_of(&[t])
        });
        trovato_kernel::import::import(&app.state, format!("{line}\n").as_bytes(), false)
            .await
            .expect("the import");
        assert_eq!(tagged(app, t).await, 1);
        assert_eq!(indexed(app, t).await, vec![id]);
    });
}

/// Another site's tagging never moves this site's count: a post on another
/// site naming this site's tag counts nowhere, and one naming its own site's
/// tag moves only that tag.
#[test]
fn another_sites_tagging_never_moves_this_sites_count() {
    run_test(async {
        let app = shared_app().await;
        let (mine, _) = site(app, "mine").await;
        let (theirs, _) = site(app, "theirs").await;
        let mine_category = on_site(mine, vocabulary(app)).await;
        let theirs_category = on_site(theirs, vocabulary(app)).await;
        let types = post_type(app, &mine_category).await;
        let mine_tag = on_site(mine, tag(app, &mine_category, "shared-slug")).await;
        let theirs_tag = on_site(theirs, tag(app, &theirs_category, "shared-slug")).await;

        on_site(mine, post(app, &types, &[mine_tag])).await;
        assert_eq!(tagged(app, mine_tag).await, 1);
        // Written by the model, past `ItemService`'s field check (which
        // refuses a tag outside the field's vocabulary), as a writer that
        // does not check might: the store itself must not count it.
        let foreign = on_site(
            theirs,
            trovato_kernel::models::Item::create(
                &app.db,
                new_post(&types, "bg11p7 foreign", &[mine_tag, theirs_tag]),
            ),
        )
        .await
        .expect("the other site's post")
        .id;
        assert_eq!(
            tagged(app, mine_tag).await,
            1,
            "another site's post never counts here"
        );
        assert_eq!(tagged(app, theirs_tag).await, 1);
        let rows: Vec<Uuid> =
            sqlx::query_scalar("SELECT tag_id FROM item_tag_index WHERE item_id = $1")
                .bind(foreign)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(
            rows,
            vec![theirs_tag],
            "no index row names another site's tag"
        );
        let tenants: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT tenant_id FROM item_tag_index WHERE tag_id = ANY($1)",
        )
        .bind(vec![mine_tag, theirs_tag])
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(tenants.len(), 2, "each row carries its own site");
    });
}

/// Wait until a statement is waiting on the backend `pid`'s locks, while
/// `task` has not finished.
async fn wait_on<T>(app: &TestApp, pid: i32, task: &tokio::task::JoinHandle<T>) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
             WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&app.db)
        .await
        .unwrap();
        if waiting {
            return;
        }
        assert!(!task.is_finished(), "the task must wait for the lock");
        tokio::task::yield_now().await;
    }
}

/// A delete that starts while a tagging of the same post is still open waits
/// for it, and then takes the tagging's count with the post: no count is
/// left for a row the foreign key's cascade removed.
#[test]
fn a_delete_during_an_open_tagging_takes_its_count() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("open-{}", suffix())).await;
        let id = post(app, &types, &[]).await;

        // A tagging as every item write makes one, left open: the item's row
        // lock, then its index row and its count.
        let mut open = app.db.begin().await.unwrap();
        let writer: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *open)
            .await
            .unwrap();
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(id)
            .bind(tags_of(&[t]))
            .execute(&mut *open)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO item_tag_index (tag_id, item_id, created, tenant_id) \
             SELECT $1, id, created, tenant_id FROM item WHERE id = $2",
        )
        .bind(t)
        .bind(id)
        .execute(&mut *open)
        .await
        .unwrap();
        trovato_kernel::aggregate::apply(
            &mut open,
            &[trovato_kernel::aggregate::Delta::new(
                trovato_kernel::aggregate::TAGGED,
                t.to_string(),
                trovato_kernel::aggregate::PUBLISHED,
                1,
            )],
        )
        .await
        .unwrap();

        let state = app.state.clone();
        let delete = tokio::spawn(async move { state.items().delete(id, &admin()).await });
        wait_on(app, writer, &delete).await;
        open.commit().await.unwrap();
        assert!(delete.await.unwrap().expect("the delete"));
        assert_eq!(
            tagged(app, t).await,
            0,
            "the delete took the tagging's count with the post"
        );
        assert!(indexed(app, t).await.is_empty());
    });
}

/// Erasing a site's account from the network's host takes its posts, which
/// are on its own site, and their counts with them: the release covers the
/// same posts the erasure deletes, whatever host asked for it.
#[test]
fn erasing_an_account_from_the_network_host_releases_its_counts() {
    run_test(async {
        let app = shared_app().await;
        let (theirs, _) = site(app, "erase").await;
        let category = on_site(theirs, vocabulary(app)).await;
        let types = post_type(app, &category).await;
        let t = on_site(theirs, tag(app, &category, "erased")).await;
        let name = format!("bg11p7er{}", suffix());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        // An account of the site, as its own sign up makes one.
        let (author, home): (Uuid, Uuid) = sqlx::query_as(
            "UPDATE users SET tenant_id = $2 WHERE name = $1 RETURNING id, tenant_id",
        )
        .bind(&name)
        .bind(theirs)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(author)
                .execute(&pool)
                .await;
        });
        assert_eq!(home, theirs, "an account of the site");
        let mut input = new_post(&types, "bg11p7 erased", &[t]);
        input.author_id = author;
        on_site(theirs, trovato_kernel::models::Item::create(&app.db, input))
            .await
            .expect("the post");
        assert_eq!(tagged(app, t).await, 1);

        let network = Scope {
            tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        };
        assert!(
            tenant_scope::scope(
                network,
                Box::pin(trovato_kernel::models::User::delete(&app.db, author))
            )
            .await
            .expect("the erasure")
        );
        assert_eq!(
            tagged(app, t).await,
            0,
            "the post went, and its count with it"
        );
        assert!(indexed(app, t).await.is_empty());
    });
}

// =============================================================================
// The rebuild
// =============================================================================

/// Run `trovato aggregates rebuild tagged --site <machine>` against the
/// suite's database, with a clean environment, and return what it printed.
async fn rebuild_site(machine: &str) -> String {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", common::project_root().join("templates"))
        .env("STATIC_DIR", common::project_root().join("static"))
        .env("COOKIE_SECURE", "never")
        .args(["aggregates", "rebuild", "tagged", "--site", machine])
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "trovato aggregates rebuild failed: {:?}\n--- stdout\n{stdout}--- stderr\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// `trovato aggregates rebuild` restores a hand corrupted count, a lost index
/// row and a row moved to another site, and a second run changes nothing.
#[test]
fn the_rebuild_restores_a_hand_corrupted_row() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, machine) = site(app, "rebuild").await;
        let category = on_site(tenant, vocabulary(app)).await;
        let types = post_type(app, &category).await;
        let t = on_site(tenant, tag(app, &category, "rebuilt")).await;
        let a = on_site(tenant, post(app, &types, &[t])).await;
        let b = on_site(tenant, post(app, &types, &[t])).await;
        assert_eq!(tagged(app, t).await, 2);

        sqlx::query(
            "UPDATE item_aggregate SET value = 999 \
             WHERE name = 'tagged' AND key = $1 AND scope = 'published'",
        )
        .bind(t.to_string())
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query("DELETE FROM item_tag_index WHERE item_id = $1")
            .bind(a)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("UPDATE item_tag_index SET tenant_id = $2 WHERE item_id = $1")
            .bind(b)
            .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(tagged(app, t).await, 999);

        rebuild_site(&machine).await;
        assert_eq!(tagged(app, t).await, 2, "the count is restored");
        let mut listed = indexed(app, t).await;
        listed.sort();
        let mut expected = vec![a, b];
        expected.sort();
        assert_eq!(listed, expected, "the index row is restored");
        let row_site: Uuid =
            sqlx::query_scalar("SELECT tenant_id FROM item_tag_index WHERE item_id = $1")
                .bind(b)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(row_site, tenant, "the row is its item's site's again");

        rebuild_site(&machine).await;
        assert_eq!(tagged(app, t).await, 2, "a second run changes nothing");
    });
}

/// A tagging made while the rebuild holds a key between its count and its
/// write waits for the rebuild's lock and is still in the final value: no
/// committed delta is lost or counted twice.
#[test]
fn a_tagging_during_the_rebuild_hold_is_in_the_final_value() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("barrier-{}", suffix())).await;
        post(app, &types, &[t]).await;
        post(app, &types, &[t]).await;
        let late = post(app, &types, &[]).await;

        let (counted_tx, counted_rx) = tokio::sync::oneshot::channel::<i32>();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let pool = app.db.clone();
        let key = t.to_string();
        let rebuild = tokio::spawn(async move {
            trovato_kernel::aggregate::rebuild_key_with(
                &pool,
                trovato_kernel::aggregate::TAGGED,
                &key,
                move |pid| async move {
                    counted_tx.send(pid).expect("the test waits");
                    go_rx.await.expect("the test releases the rebuild");
                },
            )
            .await
        });
        let rebuild_pid = counted_rx.await.expect("the rebuild counted");

        // The tagging starts while the rebuild holds the key; its delta
        // waits on the rebuild's row lock.
        let state = app.state.clone();
        let tagging = tokio::spawn(async move {
            state
                .items()
                .update(
                    late,
                    UpdateItem {
                        fields: Some(tags_of(&[t])),
                        ..no_change()
                    },
                    &admin(),
                )
                .await
        });
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(rebuild_pid)
            .fetch_one(&app.db)
            .await
            .unwrap();
            if waiting {
                break;
            }
            assert!(
                !tagging.is_finished(),
                "the tagging must wait for the rebuild"
            );
            tokio::task::yield_now().await;
        }
        go_tx.send(()).expect("the rebuild waits");
        let written = rebuild.await.unwrap().expect("the rebuild");
        assert_eq!(written, 2, "the rebuild counted what was committed");
        tagging
            .await
            .unwrap()
            .expect("the tagging")
            .expect("the item");
        assert_eq!(
            tagged(app, t).await,
            3,
            "the waiting tagging is in the final value"
        );
    });
}

// =============================================================================
// The tag page
// =============================================================================

async fn body_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// GET `path` as an anonymous visitor through the gather route router `main`
/// builds at startup, returning the status, the page and every statement the
/// request ran.
async fn get_route(
    app: &TestApp,
    query: &GatherQuery,
    path: &str,
) -> (StatusCode, String, Vec<String>) {
    use trovato_kernel::telemetry::RequestProfile;
    use trovato_kernel::telemetry::profile;
    let session_layer = trovato_kernel::session::create_session_layer(
        &trovato_test_utils::env::redis_url(),
        tower_sessions::cookie::SameSite::Strict,
        trovato_kernel::session::CookieSecure::Always,
    )
    .await
    .expect("create session layer");
    let router = trovato_kernel::routes::gather_routes::build_gather_route_router(
        std::slice::from_ref(query),
    )
    .with_state(app.state.clone())
    .layer(axum::Extension(ResolvedLanguage("en".to_string())))
    .layer(session_layer);
    let request_profile = Arc::new(RequestProfile::new(None, true));
    let response = profile::scope(
        request_profile.clone(),
        router.oneshot(Request::get(path).body(Body::empty()).unwrap()),
    )
    .await
    .expect("serve");
    let status = response.status();
    let html = body_of(response).await;
    (status, html, request_profile.snapshot().statements)
}

/// The binary's one global subscriber, which records statements into the
/// request profile: a scoped one can miss the first statement of a callsite
/// whose interest was cached before it existed.
fn listen_to_statements() {
    use tracing_subscriber::layer::SubscriberExt;
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("the only subscriber in this binary");
    });
}

/// The `href` of the pager link with `rel`, unescaped as Tera escapes it.
fn link(html: &str, rel: &str) -> Option<String> {
    let at = html.find(&format!("rel=\"{rel}\""))?;
    let start = html[..at].rfind("href=\"")? + "href=\"".len();
    let end = start + html[start..].find('"')?;
    Some(
        html[start..end]
            .replace("&#x2F;", "/")
            .replace("&#x3D;", "=")
            .replace("&amp;", "&"),
    )
}

/// A tag page pages by cursor over `item_tag_index`, newest first: "next"
/// and "previous", never a total, and no `count(*)` among its statements.
#[test]
fn the_tag_page_pages_by_cursor_with_no_total() {
    listen_to_statements();
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let s = suffix();
        let slug = format!("paged-{s}");
        let t = tag(app, &category, &slug).await;
        let mut titles = Vec::new();
        for n in 1..=5 {
            let title = format!("Paged {s} {n}");
            let mut input = new_post(&types, &title, &[t]);
            input.status = Some(1);
            let id = app
                .state
                .items()
                .create(input, &admin())
                .await
                .expect("create")
                .id;
            // Distinct, increasing dates: the newest is post 5. A write of
            // the date moves the post's place in the index.
            app.state
                .items()
                .update(
                    id,
                    UpdateItem {
                        created: Some(1_700_000_000_i64 + n),
                        ..no_change()
                    },
                    &admin(),
                )
                .await
                .expect("the date")
                .expect("the item");
            titles.push(title);
        }
        // A post holding the tag but unpublished is never listed.
        let hidden = post(app, &types, &[t]).await;
        set_status(app, hidden, 0).await;

        let query_id = format!("bg11p7_page_{s}");
        let base = format!("/bg11p7-{s}");
        let query: GatherQuery = serde_json::from_value(json!({
            "query_id": query_id,
            "label": "Tagged posts",
            "definition": {
                "base_table": "item",
                "item_type": types,
                "filters": [
                    { "field": "status", "operator": "equals", "value": 1 },
                    { "field": "fields.field_tags", "operator": "has_tag",
                      "value": { "url_arg": "tag" } }
                ],
                "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
            },
            "display": {
                "format": "list",
                "items_per_page": 2,
                "pager": { "enabled": true, "style": "full" },
                "wrapper": { "summary": true },
                "routes": [
                    { "path": format!("{base}/tag/{{tag}}"),
                      "params": [{ "segment": "tag", "param": "tag", "tag_category": category }] }
                ]
            },
            "plugin": "core"
        }))
        .expect("the gather deserializes");
        app.state
            .gather()
            .register_query(query.clone())
            .await
            .expect("register the gather");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                .bind(&query_id)
                .execute(&pool)
                .await;
        });

        let (status, first, statements) =
            get_route(app, &query, &format!("{base}/tag/{slug}")).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert!(
            first.contains(&titles[4]) && first.contains(&titles[3]),
            "{first}"
        );
        assert!(!first.contains(&titles[2]), "two a page: {first}");
        assert!(
            !first.contains(" of 5") && !first.contains(" of 6") && !first.contains("of at least"),
            "an anonymous visitor sees no total: {first}"
        );
        assert!(
            link(&first, "prev").is_none(),
            "the first page has no previous"
        );
        assert!(
            statements.iter().any(|s| s.contains("item_tag_index")),
            "the page reads item_tag_index: {statements:#?}"
        );
        assert!(
            !statements
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("count(")),
            "the tag page runs no count: {statements:#?}"
        );

        let next = link(&first, "next").expect("a next link");
        let (status, second, statements) = get_route(app, &query, &next).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert!(
            second.contains(&titles[2]) && second.contains(&titles[1]),
            "{second}"
        );
        assert!(
            !second.contains(&titles[4]) && !second.contains(&titles[0]),
            "{second}"
        );
        assert!(
            !statements
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("count(")),
            "{statements:#?}"
        );

        let last_link = link(&second, "next").expect("a next link from the second page");
        let (_, third, _) = get_route(app, &query, &last_link).await;
        assert!(third.contains(&titles[0]), "{third}");
        assert!(
            link(&third, "next").is_none(),
            "the last page has no next: {third}"
        );

        let back = link(&second, "prev").expect("a previous link");
        let (_, again, _) = get_route(app, &query, &back).await;
        assert!(
            again.contains(&titles[4]) && again.contains(&titles[3]) && !again.contains(&titles[2]),
            "previous returns to the first page: {again}"
        );

        // The route's JSON pages the same way: no total it could not count,
        // and the `page_at` of the next page.
        let (status, json_first, _) =
            get_route(app, &query, &format!("{base}/tag/{slug}?format=json")).await;
        assert_eq!(status, StatusCode::OK, "{json_first}");
        let body: Value = serde_json::from_str(&json_first).expect("JSON");
        assert_eq!(body["pager"]["total_is_lower_bound"], json!(true), "{body}");
        let token = body["pager"]["next_page_at"]
            .as_str()
            .expect("a next page_at");
        let (status, json_second, _) = get_route(
            app,
            &query,
            &format!(
                "{base}/tag/{slug}?format=json&page_at={}",
                urlencoding::encode(token)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{json_second}");
        assert!(
            json_second.contains(&titles[2]) && json_second.contains(&titles[1]),
            "{json_second}"
        );
        assert!(!json_second.contains(&titles[4]), "{json_second}");
    });
}

/// `n` published posts of `item_type` holding `t`, written directly with
/// their index rows, dated 1 to `n`; removed with the type's items.
async fn seed_tagged(app: &TestApp, item_type: &str, t: Uuid, n: i32) {
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
         SELECT gen_random_uuid(), $1, 'bg11p7 seeded ' || n, $2, 1, n, n, $3, 'en' \
         FROM generate_series(1, $4) n",
    )
    .bind(item_type)
    .bind(Uuid::nil())
    .bind(tags_of(&[t]))
    .bind(n)
    .execute(&app.db)
    .await
    .expect("seed the posts");
    sqlx::query(
        "INSERT INTO item_tag_index (tag_id, item_id, created, tenant_id) \
         SELECT $1, id, created, tenant_id FROM item WHERE type = $2",
    )
    .bind(t)
    .bind(item_type)
    .execute(&app.db)
    .await
    .expect("seed the index");
}

/// The tag gather over `item_type`'s `field_tags`, newest first.
fn tag_definition(item_type: &str, t: Uuid) -> trovato_kernel::gather::QueryDefinition {
    serde_json::from_value(json!({
        "base_table": "item",
        "item_type": item_type,
        "filters": [
            { "field": "status", "operator": "equals", "value": 1 },
            { "field": "fields.field_tags", "operator": "has_tag", "value": t.to_string() }
        ],
        "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
    }))
    .expect("the definition")
}

fn per_page(n: u32) -> trovato_kernel::gather::QueryDisplay {
    trovato_kernel::gather::QueryDisplay {
        items_per_page: Some(n),
        ..Default::default()
    }
}

fn as_viewer(viewer: UserContext) -> trovato_kernel::gather::QueryContext {
    trovato_kernel::gather::QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer),
        ..Default::default()
    }
}

/// A tag page whose posts the viewer may not see stops at the access scan
/// cap in a handful of statements, and its links never name a post it
/// refused: with no row shown it links nowhere, and a page that shows rows
/// links on from the last of them.
#[test]
fn a_tag_page_past_the_scan_cap_names_no_hidden_post() {
    listen_to_statements();
    run_test(async {
        use trovato_kernel::telemetry::{RequestProfile, profile};
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("cap-{}", suffix())).await;
        // More than one page's scan reads (the access pass's `max_scan`, 1000).
        seed_tagged(app, &types, t, 1010).await;
        let definition = tag_definition(&types, t);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;

        // Signed in without `access content`: every post is refused.
        let refused = as_viewer(UserContext::authenticated(Uuid::now_v7(), vec![]));
        let request = Arc::new(RequestProfile::new(None, true));
        let result = profile::scope(
            request.clone(),
            app.state.gather().execute_definition(
                &definition,
                &per_page(10),
                1,
                Default::default(),
                live,
                &refused,
            ),
        )
        .await
        .expect("the page");
        assert!(result.items.is_empty(), "every post is refused");
        assert!(result.access_capped, "the scan stopped at its cap");
        let links = result.cursor.expect("read by cursor");
        assert!(
            links.next.is_none() && links.prev.is_none(),
            "no link names a refused post: {links:?}"
        );
        let reads = request
            .snapshot()
            .statements
            .iter()
            .filter(|s| s.contains("item_tag_index"))
            .count();
        assert!(
            reads <= 8,
            "the scan reads in growing batches, {reads} statements"
        );

        // Someone who sees them: ten newest, and "next" names the tenth.
        let result = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &per_page(10),
                1,
                Default::default(),
                live,
                &as_viewer(admin()),
            )
            .await
            .expect("the page");
        assert_eq!(result.items.len(), 10);
        let last = result.items[9]["id"]
            .as_str()
            .expect("an id")
            .replace('-', "");
        let next = result.cursor.and_then(|c| c.next).expect("a next link");
        assert!(next.ends_with(&last), "{next} names the last row shown");
    });
}

/// A tag page whose field takes the name `id` or `author_id` still walks its
/// own posts: each link names the post shown, not the id the row shows.
#[test]
fn a_tag_page_with_its_own_id_field_walks_its_own_posts() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("own-{}", suffix())).await;
        seed_tagged(app, &types, t, 3).await;
        let other = Uuid::now_v7();
        sqlx::query("UPDATE item SET fields = fields || $1 WHERE type = $2")
            .bind(json!({ "stand": other }))
            .bind(&types)
            .execute(&app.db)
            .await
            .expect("give each post another id to show");
        let own: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item WHERE type = $1 ORDER BY created DESC")
                .bind(&types)
                .fetch_all(&app.db)
                .await
                .expect("the posts, newest first");
        let mut definition = tag_definition(&types, t);
        definition.fields = serde_json::from_value(json!([
            { "field_name": "fields.stand", "label": "id" },
            { "field_name": "fields.stand", "label": "author_id" }
        ]))
        .expect("the fields");
        let mut context = as_viewer(admin());
        for (n, id) in own.iter().enumerate() {
            let result = app
                .state
                .gather()
                .execute_definition(
                    &definition,
                    &per_page(1),
                    1,
                    Default::default(),
                    trovato_kernel::models::stage::LIVE_STAGE_ID,
                    &context,
                )
                .await
                .expect("the page");
            assert_eq!(result.items.len(), 1, "post {n}");
            assert_eq!(result.items[0]["id"], json!(other), "the value asked for");
            assert_eq!(result.items[0]["url"], json!(format!("/item/{id}")));
            let next = result.cursor.expect("read by cursor").next;
            assert_eq!(next.is_some(), n + 1 < own.len(), "post {n}");
            if let Some(next) = next {
                assert!(next.ends_with(&id.simple().to_string()), "{next}: {id}");
                context.page_at = Some(next);
            }
        }
    });
}

/// A plugin's query pages by number and a gather offset past another
/// spread's rows reads the counted way: neither gets a cursor read, which
/// would ignore its page and its offset.
#[test]
fn numbered_and_offset_tag_reads_keep_the_counted_path() {
    run_test(async {
        let app = shared_app().await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let t = tag(app, &category, &format!("numbered-{}", suffix())).await;
        seed_tagged(app, &types, t, 5).await;
        let definition = tag_definition(&types, t);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
        let ids = |result: &trovato_kernel::gather::GatherResult| -> Vec<String> {
            result
                .items
                .iter()
                .map(|row| row["id"].as_str().unwrap_or_default().to_string())
                .collect()
        };

        let plugin = |page| {
            let definition = definition.clone();
            async move {
                app.state
                    .gather()
                    .execute_for_plugin(
                        &definition,
                        page,
                        2,
                        &[live],
                        &as_viewer(admin()),
                        &trovato_kernel::gather::PluginScope::default(),
                    )
                    .await
                    .expect("the plugin's page")
            }
        };
        let first = plugin(1).await;
        let second = plugin(2).await;
        assert!(first.cursor.is_none() && second.cursor.is_none());
        assert_eq!(first.items.len(), 2);
        assert_eq!(second.items.len(), 2);
        assert!(
            ids(&first).iter().all(|id| !ids(&second).contains(id)),
            "page 2 is the next two posts"
        );

        let mut offset = per_page(2);
        offset.layout.offset = 4;
        let result = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &offset,
                1,
                Default::default(),
                live,
                &as_viewer(admin()),
            )
            .await
            .expect("the page");
        assert!(result.cursor.is_none(), "an offset gather is counted");
    });
}

/// The tag page's whole statement, the keyset read with each entry's post read
/// by its id, visits at most one page of index entries and one post per entry
/// for a tag on 100,000 posts at a deep cursor, at production statistics: the
/// rows and pages of far larger tables written into `pg_class` after the last
/// `ANALYZE`, with autovacuum off so nothing writes them back. The seed skips
/// the item table's own triggers (search text, field copies) to fit the time
/// budget, so the post's query tests the tag in `fields`, where the gather
/// tests it in the copy those triggers keep: the same row, read the same way,
/// by its id.
#[test]
fn the_keyset_read_visits_one_page_at_a_deep_cursor() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg11p7_plans").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate");
        let pool = db.pool();
        let tenant: Uuid = sqlx::query_scalar("SELECT id FROM tenant ORDER BY created LIMIT 1")
            .fetch_one(pool)
            .await
            .expect("the default site");
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, weight, tenant_id) \
             VALUES ('bg11p7', 'bg11p7', 0, 0, $1)",
        )
        .bind(tenant)
        .execute(pool)
        .await
        .expect("seed the vocabulary");
        let t: Uuid = sqlx::query_scalar(
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed, tenant_id) \
             VALUES (md5('bg11p7:tag')::uuid, 'bg11p7', 'Busy', 0, 0, 0, $1) RETURNING id",
        )
        .bind(tenant)
        .fetch_one(pool)
        .await
        .expect("seed the tag");
        let other: Uuid = sqlx::query_scalar(
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed, tenant_id) \
             VALUES (md5('bg11p7:other')::uuid, 'bg11p7', 'Other', 0, 0, 0, $1) RETURNING id",
        )
        .bind(tenant)
        .fetch_one(pool)
        .await
        .expect("seed the other tag");
        sqlx::query("ALTER TABLE item DISABLE TRIGGER USER")
            .execute(pool)
            .await
            .expect("skip the item triggers in the scratch database");
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, item_group_id, tenant_id) \
             SELECT md5('bg11p7:' || n)::uuid, 'page', 'seed ' || n, $1, 1, n, n, 0, 0, $3, \
                    'en', md5('bg11p7:' || n)::uuid, $2 \
             FROM generate_series(1, 100000) n",
        )
        .bind(Uuid::nil())
        .bind(tenant)
        .bind(tags_of(&[t]))
        .execute(pool)
        .await
        .expect("seed the items");
        // Every post holds the busy tag; every tenth the other one too.
        sqlx::query(
            "INSERT INTO item_tag_index (tag_id, item_id, created, tenant_id) \
             SELECT $1, id, created, tenant_id FROM item WHERE type = 'page' \
             UNION ALL \
             SELECT $2, id, created, tenant_id FROM item WHERE type = 'page' AND created % 10 = 0",
        )
        .bind(t)
        .bind(other)
        .execute(pool)
        .await
        .expect("seed the tag index");
        for sql in [
            "ALTER TABLE item_tag_index SET (autovacuum_enabled = false)",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "ANALYZE item_tag_index",
            "ANALYZE item",
            // A hundred times the rows in a hundred times the pages: what a
            // site with ten million tagged posts reports.
            "UPDATE pg_class SET reltuples = reltuples * 100, relpages = relpages * 100 \
             WHERE oid IN (SELECT indexrelid FROM pg_index \
                           WHERE indrelid IN ('item_tag_index'::regclass, 'item'::regclass) \
                           UNION SELECT 'item_tag_index'::regclass \
                           UNION SELECT 'item'::regclass)",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }

        // A deep cursor: past 90,000 of the tag's 100,000 entries.
        let page: i64 = 51;
        // The gather's query for one post, as it reads a tag page's entry.
        let row_sql = format!(
            "SELECT \"item\".* FROM \"item\" WHERE \"item\".\"status\" = 1 \
             AND \"item\".\"stage_id\" = '{live}' AND (item.kind = 0) \
             AND \"item\".\"type\" = 'page' AND \"item\".\"tenant_id\" = '{tenant}' \
             AND (item.fields->'field_tags') ? '{t}' AND (item.id = k.item_id)",
            live = trovato_kernel::models::stage::LIVE_STAGE_ID,
        );
        let statement = trovato_kernel::aggregate::tag_index::page_sql(
            trovato_kernel::aggregate::tag_index::KEYSET_SQL,
            &row_sql,
            "DESC",
        );
        let plan: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {statement}"
        )))
        .bind(tenant)
        .bind(t)
        .bind(10_000_i64)
        .bind(Uuid::max())
        .bind(page)
        .fetch_one(pool)
        .await
        .expect("explain the keyset read");
        let root = plan[0]["Plan"].clone();
        let mut all = vec![&root];
        let mut i = 0;
        while i < all.len() {
            if let Some(children) = all[i]["Plans"].as_array() {
                all.extend(children.iter());
            }
            i += 1;
        }
        assert!(
            !all.iter().any(|n| n["Node Type"] == "Seq Scan"),
            "no sequential scan: {root:#}"
        );
        assert!(
            all.iter()
                .filter(|n| n["Node Type"] == "Sort")
                .all(|n| n["Actual Rows"].as_f64().unwrap_or(f64::MAX) <= page as f64),
            "no sort of more than the page: {root:#}"
        );
        let post = all
            .iter()
            .find(|n| n["Relation Name"] == "item")
            .unwrap_or_else(|| panic!("the statement reads item: {root:#}"));
        assert_eq!(
            post["Index Name"], "item_pkey",
            "each post by its id: {root:#}"
        );
        assert!(
            post["Actual Loops"].as_f64().unwrap_or(f64::MAX) <= page as f64,
            "one post read per entry: {root:#}"
        );
        let scan = all
            .iter()
            .find(|n| n["Relation Name"] == "item_tag_index")
            .unwrap_or_else(|| panic!("the read scans item_tag_index: {root:#}"));
        assert!(
            scan["Node Type"] == "Index Scan" || scan["Node Type"] == "Index Only Scan",
            "an index scan: {root:#}"
        );
        assert_eq!(scan["Index Name"], "item_tag_index_listing", "{root:#}");
        let visited = scan["Actual Rows"].as_f64().unwrap_or(f64::MAX)
            + scan["Rows Removed by Filter"].as_f64().unwrap_or(0.0)
            + scan["Rows Removed by Index Recheck"]
                .as_f64()
                .unwrap_or(0.0);
        assert!(
            visited <= page as f64,
            "at most one page of index entries visited, saw {visited}: {root:#}"
        );
    });
}

// =============================================================================
// The category admin screen
// =============================================================================

/// GET `path` with `cookies`, returning the status and the page.
async fn get_as(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_of(response).await)
}

/// A holder of `administer categories` sees each tag's published items and
/// may order the tags by them, most used first, with the listing's own sort,
/// which keeps a filter; a holder of a term permission alone sees no count.
#[test]
fn the_category_admin_shows_and_orders_by_use_to_administrators_only() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        let category = vocabulary(app).await;
        let types = post_type(app, &category).await;
        let s = suffix();
        // Weight order puts the least used first.
        let mut tags = Vec::new();
        for (weight, uses) in [(0, 1), (1, 3), (2, 2)] {
            let id = Tag::create(
                &app.db,
                CreateTag {
                    category_id: category.clone(),
                    label: format!("Used{uses}x{s}"),
                    description: None,
                    slug: Some(format!("used-{uses}-{s}")),
                    weight: Some(weight),
                    parent_ids: None,
                },
            )
            .await
            .expect("create the tag")
            .id;
            for _ in 0..uses {
                post(app, &types, &[id]).await;
            }
            tags.push(id);
        }
        let place = |html: &str, uses: u32| {
            html.find(&format!("Used{uses}x{s}"))
                .unwrap_or_else(|| panic!("tag used {uses} times listed: {html}"))
        };
        let path = format!("/admin/structure/categories/{category}/tags");

        let (_, admin) = common::owned_login(app, "bg11p7adm", true).await;
        let (status, html) = get_as(app, &path, &admin).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("Published items"), "{html}");
        assert!(place(&html, 1) < place(&html, 3), "weight order by default");
        let (status, html) = get_as(app, &format!("{path}?sort=-uses"), &admin).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            place(&html, 3) < place(&html, 2) && place(&html, 2) < place(&html, 1),
            "most used first: {html}"
        );
        // The sort buttons submit the sort form, which carries the filter.
        let (status, html) = get_as(app, &format!("{path}?q=Used3x{s}"), &admin).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let form = &html[html.find("id=\"list-sort\"").expect("the sort form")..];
        let form = &form[..form.find("</form>").expect("the sort form ends")];
        assert!(
            form.contains(&format!("name=\"q\" value=\"Used3x{s}\"")),
            "sorting keeps the filter: {form}"
        );

        let (_, editor) = common::user_holding(app, "bg11p7ed", &["create category terms"]).await;
        let (status, html) = get_as(app, &format!("{path}?sort=-uses"), &editor).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            !html.contains("Published items"),
            "no count for a term editor: {html}"
        );
        assert!(place(&html, 1) < place(&html, 3), "and no order by use");
    });
}
