#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Tags as items (BG11 part 12): `ItemService` creates, edits, deletes and
//! reads category tags stored as items of kind `tag`, with the rules the
//! `category_tag` table's writers hold, and the tree in `item_tag_parent`.
//!
//! The site still uses `category_tag`: no route here writes a tag item. The
//! tests write through `ItemService` and read rows back with SQL, and the
//! listing test shows that a tag item is on no page.
//!
//! This file builds its own app over the shared database with the in tree
//! plugins on its search path and `test_owned_vocabulary` installed, so an
//! owned category's tags ask a real owner plugin; the category tag taps go to
//! `test_lifecycle_taps`, loaded in a runtime of the test's own as
//! `plugin_lifecycle_taps_test` does. Every category here is named `bg11p12_…`
//! and is removed with its tags when its test ends. The plans of the reads are
//! in `tag_items_plan_test`.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{SiteLock, TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::content::kind::LiveOnly;
use trovato_kernel::content::owned_vocabulary::{self, OwnerAccess};
use trovato_kernel::content::tag_kind::{self, NewTag, TagChange, TagItem, TagRefused};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{Category, CreateItem, SiteConfig, UpdateItem};
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry, UserContext};
use uuid::Uuid;

const OWNER_PLUGIN: &str = "test_owned_vocabulary";
const TAPS_PLUGIN: &str = "test_lifecycle_taps";
/// The owner type `test_owned_vocabulary` declares, and its declared
/// permission.
const CLUB: &str = "club";
const ALL_CLUBS: &str = "administer every club's categories";

/// The lock `plugin_lifecycle_taps_test` takes around the taps fixture.
static TAPS: SiteLock = SiteLock::new("plugin_test_lifecycle_taps");

// =============================================================================
// Fixture
// =============================================================================

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// An app over the shared database with `test_owned_vocabulary` installed and
/// loaded, so `tap_vocabulary_owner_access` reaches it.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        // In the plugin's status turn, which puts its row back as it was once
        // the app has loaded it: no other target loads it because this one ran.
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns_put_back(
                &[OWNER_PLUGIN],
                build_app(),
            ))
        })
        .join()
        .expect("tag items app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, OWNER_PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{OWNER_PLUGIN}': {e:#}"));
    pool.close().await;
    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn holder(permissions: &[&str]) -> UserContext {
    UserContext::authenticated(
        Uuid::now_v7(),
        permissions.iter().map(|p| p.to_string()).collect(),
    )
}

fn visitor(permissions: &[&str]) -> UserContext {
    let mut user = UserContext::anonymous();
    user.permissions = permissions.iter().map(|p| p.to_string()).collect();
    user
}

/// A category of the test's own with `hierarchy` (0 flat, 1 one parent, 2
/// several), and `owner` when an owner plugin owns it; removed with its tag
/// items when the test ends.
async fn category(app: &TestApp, hierarchy: i16, owner: Option<(&str, &str)>) -> String {
    let id = format!("bg11p12_{}", suffix());
    let (pool, owned) = (app.db.clone(), id.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM site_config WHERE key IN (SELECT 'plugin.test_lifecycle_taps.t.' \
             || replace(id::text, '-', '') FROM item WHERE category_id = $1)",
            "DELETE FROM item WHERE category_id = $1",
            "DELETE FROM category WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    sqlx::query(
        "INSERT INTO category (id, label, hierarchy, weight, owner_type, owner_id) \
         VALUES ($1, 'Tag items', $2, 0, $3, $4)",
    )
    .bind(&id)
    .bind(hierarchy)
    .bind(owner.map(|o| o.0))
    .bind(owner.map(|o| o.1))
    .execute(&app.db)
    .await
    .expect("create the category");
    app.state.categories().invalidate_cache(&id);
    id
}

fn new_tag(category: &str, label: &str, parents: &[Uuid]) -> NewTag {
    NewTag {
        category_id: category.to_string(),
        label: label.to_string(),
        description: None,
        slug: None,
        weight: None,
        parent_ids: parents.to_vec(),
        owner_key: None,
        fields: Default::default(),
    }
}

async fn make(app: &TestApp, category: &str, label: &str, parents: &[Uuid]) -> TagItem {
    app.state
        .items()
        .create_tag(new_tag(category, label, parents), &admin())
        .await
        .unwrap_or_else(|e| panic!("create the tag {label}: {e:#}"))
}

fn reparent(parents: &[Uuid]) -> TagChange {
    TagChange {
        parent_ids: Some(parents.to_vec()),
        ..Default::default()
    }
}

/// The field and code of the one field error `result` was refused with.
fn field_error<T: std::fmt::Debug>(result: anyhow::Result<T>) -> (String, String) {
    let e = result.expect_err("refused");
    match e.downcast_ref::<InvalidFieldValues>() {
        Some(InvalidFieldValues(errors)) => {
            assert_eq!(errors.len(), 1, "one error: {errors:?}");
            (errors[0].field.clone(), errors[0].code.to_string())
        }
        None => panic!("not a field error: {e:#}"),
    }
}

/// The tag refusal `result` carries.
fn refusal<T: std::fmt::Debug>(result: anyhow::Result<T>) -> TagRefused {
    let e = result.expect_err("refused");
    match e.downcast_ref::<TagRefused>() {
        Some(refused) => *refused,
        None => panic!("not a tag refusal: {e:#}"),
    }
}

/// The shared Live only refusal of `result`, which names the kind.
fn live_only<T: std::fmt::Debug>(result: anyhow::Result<T>) -> LiveOnly {
    let e = result.expect_err("refused");
    match e.downcast_ref::<LiveOnly>() {
        Some(refused) => refused.clone(),
        None => panic!("not a Live only refusal: {e:#}"),
    }
}

/// The parents `item_tag_parent` holds for `tag`.
async fn edges(app: &TestApp, tag: Uuid) -> BTreeSet<Uuid> {
    sqlx::query_scalar::<_, Uuid>("SELECT parent_id FROM item_tag_parent WHERE tag_id = $1")
        .bind(tag)
        .fetch_all(&app.db)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

fn set(ids: &[Uuid]) -> BTreeSet<Uuid> {
    ids.iter().copied().collect()
}

// =============================================================================
// Parents
// =============================================================================

/// A category that takes several parents gives a tag item all it names, in
/// its `parent` field and in `item_tag_parent`, in the item's own row.
#[test]
fn a_tag_takes_several_parents_where_its_category_allows_them() {
    run_test(async {
        let app = app();
        let c = category(app, 2, None).await;
        let a = make(app, &c, "A", &[]).await;
        let b = make(app, &c, "B", &[]).await;
        let child = make(app, &c, "Child", &[b.id, a.id]).await;
        assert_eq!(set(&child.parent_ids), set(&[a.id, b.id]));
        assert_eq!(edges(app, child.id).await, set(&[a.id, b.id]));
        assert!(edges(app, a.id).await.is_empty(), "a root has no edge");

        let (kind, category_id, fields): (i16, Option<String>, Value) =
            sqlx::query_as("SELECT kind, category_id, fields FROM item WHERE id = $1")
                .bind(child.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(kind, 2, "a tag item is of kind tag");
        assert_eq!(category_id.as_deref(), Some(c.as_str()));
        let mut held: Vec<String> = fields["parent"]
            .as_array()
            .expect("the parent field holds a list")
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        held.sort();
        let mut wanted = vec![a.id.to_string(), b.id.to_string()];
        wanted.sort();
        assert_eq!(held, wanted, "the field is the source, the table its index");

        // Dropping one parent drops its edge.
        let changed = app
            .state
            .items()
            .update_tag(child.id, reparent(&[a.id]), &admin())
            .await
            .unwrap()
            .expect("the tag");
        assert_eq!(changed.parent_ids, vec![a.id]);
        assert_eq!(edges(app, child.id).await, set(&[a.id]));
    });
}

/// One parent where the category allows one, none where it is flat: what
/// asks for more is refused on the `parent` field, and nothing is written.
#[test]
fn a_second_parent_is_refused_where_one_is_allowed_and_any_where_none_is() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let single = category(app, 1, None).await;
        let a = make(app, &single, "A", &[]).await;
        let b = make(app, &single, "B", &[]).await;
        let child = make(app, &single, "Child", &[a.id]).await;
        assert_eq!(edges(app, child.id).await, set(&[a.id]));
        assert_eq!(
            field_error(
                items
                    .create_tag(new_tag(&single, "Two", &[a.id, b.id]), &admin())
                    .await
            ),
            ("parent".to_string(), tag_kind::ONE_PARENT.to_string())
        );
        assert_eq!(
            field_error(
                items
                    .update_tag(child.id, reparent(&[a.id, b.id]), &admin())
                    .await
            ),
            ("parent".to_string(), tag_kind::ONE_PARENT.to_string())
        );
        assert_eq!(edges(app, child.id).await, set(&[a.id]), "left as it was");

        let flat = category(app, 0, None).await;
        let root = make(app, &flat, "Root", &[]).await;
        let other = make(app, &flat, "Other", &[]).await;
        assert_eq!(
            field_error(
                items
                    .create_tag(new_tag(&flat, "Under", &[root.id]), &admin())
                    .await
            ),
            ("parent".to_string(), tag_kind::FLAT.to_string())
        );
        assert_eq!(
            field_error(
                items
                    .update_tag(other.id, reparent(&[root.id]), &admin())
                    .await
            ),
            ("parent".to_string(), tag_kind::FLAT.to_string())
        );
        let titles: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item WHERE category_id = ANY($1)")
                .bind(vec![single.clone(), flat.clone()])
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(titles, 5, "no refused tag was stored");
    });
}

/// A parent must be a tag of the same category on the same site: one of
/// another category, of another site, an item of another kind, or the tag
/// itself is refused.
#[test]
fn a_parent_of_another_category_or_site_is_refused() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let elsewhere = category(app, 2, None).await;
        let mine = make(app, &c, "Mine", &[]).await;
        let theirs = make(app, &elsewhere, "Theirs", &[]).await;
        let not_found = ("parent".to_string(), tag_kind::PARENT_NOT_FOUND.to_string());
        assert_eq!(
            field_error(
                items
                    .create_tag(new_tag(&c, "Child", &[theirs.id]), &admin())
                    .await
            ),
            not_found
        );
        assert_eq!(
            field_error(
                items
                    .update_tag(mine.id, reparent(&[theirs.id]), &admin())
                    .await
            ),
            not_found
        );
        assert_eq!(
            field_error(
                items
                    .update_tag(mine.id, reparent(&[mine.id]), &admin())
                    .await
            ),
            ("parent".to_string(), tag_kind::CYCLE.to_string()),
            "a tag is not its own parent"
        );

        // A tag item of the same category on another site.
        let site = Uuid::now_v7();
        let machine = format!("bg11p12-{}", suffix());
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(site).execute(&pool).await;
            }
        });
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(&machine)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO category (tenant_id, id, label, hierarchy) VALUES ($1, $2, $2, 2)",
        )
        .bind(site)
        .bind(&c)
        .execute(&app.db)
        .await
        .expect("the site's own category of the name");
        let foreign = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, category_id) \
             VALUES ($1, 'tag', 'Foreign', $2, 1, 1, 1, 0, 0, '{\"weight\": 0}', 'en', $3, $4)",
        )
        .bind(foreign)
        .bind(Uuid::nil())
        .bind(site)
        .bind(&c)
        .execute(&app.db)
        .await
        .expect("another site's tag");
        assert_eq!(
            field_error(
                items
                    .create_tag(new_tag(&c, "Child", &[foreign]), &admin())
                    .await
            ),
            not_found
        );

        // A content item is no parent.
        let page = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "page".to_string(),
                    title: format!("bg11p12 page {}", suffix()),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: None,
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("a page");
        let page_id = page.id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(page_id)
                .execute(&pool)
                .await;
        });
        assert_eq!(
            field_error(
                items
                    .create_tag(new_tag(&c, "Child", &[page_id]), &admin())
                    .await
            ),
            not_found
        );
        assert!(edges(app, mine.id).await.is_empty());
    });
}

/// A change of parents that would make a tag its own ancestor is refused,
/// however long the way round.
#[test]
fn a_cycle_is_refused() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let a = make(app, &c, "A", &[]).await;
        let b = make(app, &c, "B", &[a.id]).await;
        let d = make(app, &c, "D", &[b.id]).await;
        let cycle = ("parent".to_string(), tag_kind::CYCLE.to_string());
        assert_eq!(
            field_error(items.update_tag(a.id, reparent(&[d.id]), &admin()).await),
            cycle
        );
        assert_eq!(
            field_error(items.update_tag(a.id, reparent(&[b.id]), &admin()).await),
            cycle
        );
        assert!(edges(app, a.id).await.is_empty(), "nothing was written");
        // A second way down is no cycle.
        items
            .update_tag(d.id, reparent(&[b.id, a.id]), &admin())
            .await
            .expect("a second parent above")
            .expect("the tag");
        assert_eq!(edges(app, d.id).await, set(&[a.id, b.id]));
    });
}

/// Two changes at once that would make a cycle together: one of them waits
/// for the other's lock on the category, reads the tree it left, and is
/// refused. No cycle is ever stored.
#[test]
fn two_concurrent_changes_never_make_a_cycle_together() {
    run_test(async {
        let app = app();
        let c = category(app, 2, None).await;
        for round in 0..10 {
            let a = make(app, &c, &format!("A{round}"), &[]).await;
            let b = make(app, &c, &format!("B{round}"), &[]).await;
            let items = app.state.items();
            let who = admin();
            let (first, second) = tokio::join!(
                items.update_tag(a.id, reparent(&[b.id]), &who),
                items.update_tag(b.id, reparent(&[a.id]), &who),
            );
            let outcomes = [first.is_ok(), second.is_ok()];
            assert_eq!(
                outcomes.iter().filter(|ok| **ok).count(),
                1,
                "round {round}: exactly one change stands"
            );
            let refused = if first.is_ok() { second } else { first };
            assert_eq!(
                field_error(refused),
                ("parent".to_string(), tag_kind::CYCLE.to_string())
            );
            let stored = edges(app, a.id).await.len() + edges(app, b.id).await.len();
            assert_eq!(stored, 1, "round {round}: one edge");
        }
    });
}

// =============================================================================
// Slugs
// =============================================================================

/// A slug is unique in its category on its site: a second tag of the
/// category with it is a `unique` refusal of the `slug` field, a tag of
/// another category may have it, and a tag made without one gets a free one
/// from its label, as today's tags do.
#[test]
fn a_slug_is_unique_in_its_category() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let other = category(app, 0, None).await;
        let rust = items
            .create_tag(
                NewTag {
                    slug: Some("rust".to_string()),
                    ..new_tag(&c, "Rust", &[])
                },
                &admin(),
            )
            .await
            .unwrap();
        assert_eq!(rust.slug.as_deref(), Some("rust"));
        let unique = ("slug".to_string(), "unique".to_string());
        assert_eq!(
            field_error(
                items
                    .create_tag(
                        NewTag {
                            slug: Some("rust".to_string()),
                            ..new_tag(&c, "Rust again", &[])
                        },
                        &admin()
                    )
                    .await
            ),
            unique
        );
        let go = make(app, &c, "Go", &[]).await;
        assert_eq!(go.slug.as_deref(), Some("go"), "a slug from the label");
        assert_eq!(
            field_error(
                items
                    .update_tag(
                        go.id,
                        TagChange {
                            slug: Some("rust".to_string()),
                            ..Default::default()
                        },
                        &admin()
                    )
                    .await
            ),
            unique
        );
        let free = make(app, &c, "Rust", &[]).await;
        assert_eq!(free.slug.as_deref(), Some("rust-1"), "the next free slug");
        let elsewhere = items
            .create_tag(
                NewTag {
                    slug: Some("rust".to_string()),
                    ..new_tag(&other, "Rust", &[])
                },
                &admin(),
            )
            .await
            .expect("another category may have the slug");
        assert_eq!(elsewhere.slug.as_deref(), Some("rust"));

        let found = items
            .tag_by_slug(&c, "rust")
            .await
            .unwrap()
            .expect("by slug");
        assert_eq!(found.id, rust.id);
        assert_eq!(
            items
                .tag_by_slug(&other, "rust")
                .await
                .unwrap()
                .map(|t| t.id),
            Some(elsewhere.id)
        );
        assert!(items.tag_by_slug(&c, "python").await.unwrap().is_none());
    });
}

// =============================================================================
// Reads
// =============================================================================

/// Children and descendants are read through `item_tag_parent`, a tag with
/// two ways down to it once; the category's tags page in order by weight,
/// label and id, by cursor; the autocomplete finds a prefix of the label.
#[test]
fn the_tree_and_the_lists_are_read_through_their_indexes() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let root = make(app, &c, "Root", &[]).await;
        let a = make(app, &c, "Apple", &[root.id]).await;
        let b = items
            .create_tag(
                NewTag {
                    weight: Some(-1),
                    ..new_tag(&c, "Banana", &[root.id])
                },
                &admin(),
            )
            .await
            .unwrap();
        let deep = make(app, &c, "Apricot", &[a.id, b.id]).await;
        let deeper = make(app, &c, "Avocado", &[deep.id]).await;

        let children: Vec<Uuid> = items
            .tag_children(root.id)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(children, vec![b.id, a.id], "by weight, then label");
        let mut below = items.tag_and_descendant_ids(root.id).await.unwrap();
        below.sort();
        let mut wanted = vec![root.id, a.id, b.id, deep.id, deeper.id];
        wanted.sort();
        assert_eq!(below, wanted, "each once, the tag itself first among them");
        assert_eq!(
            items.tag_and_descendant_ids(deeper.id).await.unwrap(),
            vec![deeper.id]
        );

        // Ordered pages of two, by cursor.
        let mut seen = Vec::new();
        let mut after = None;
        for _ in 0..10 {
            let page = items.tags_in_order(&c, after.as_ref(), 2).await.unwrap();
            assert!(page.tags.len() <= 2);
            seen.extend(page.tags.iter().map(|t| t.label.clone()));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(
            seen,
            vec!["Banana", "Apple", "Apricot", "Avocado", "Root"],
            "weight first, then the label"
        );

        let found: Vec<String> = items
            .tags_by_prefix(&c, "ap", 10)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.label)
            .collect();
        assert_eq!(found, vec!["Apple", "Apricot"], "case blind, in order");
        assert_eq!(items.tags_by_prefix(&c, "a", 1).await.unwrap().len(), 1);
        assert!(items.tags_by_prefix(&c, "%", 10).await.unwrap().is_empty());
    });
}

/// Deleting a tag treats what it leaves as today's delete does: its children
/// lose it as a parent and stay, and an item holding it keeps its field.
#[test]
fn deleting_a_tag_leaves_its_children_and_the_items_holding_it() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let parent = make(app, &c, "Parent", &[]).await;
        let other = make(app, &c, "Other", &[]).await;
        let child = make(app, &c, "Child", &[parent.id, other.id]).await;
        // An item of content holding the tag in a field of its own, as a
        // site stores tag ids in a field before the move of the tags.
        let holder_type = format!("bg11p12h_{}", suffix());
        let owned = holder_type.clone();
        defer_cleanup(move || async move {
            let app = self::app();
            let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&owned)
                .execute(&app.db)
                .await;
            app.cleanup_content_type(&owned).await;
        });
        app.state
            .content_types()
            .replace(
                &holder_type,
                "Tag holder",
                None,
                json!({ "fields": [
                    { "field_name": "field_topic", "field_type": { "Text": { "max_length": null } },
                      "label": "Topic" }
                ]}),
            )
            .await
            .expect("the holder's type");
        let held = json!({ "field_topic": parent.id.to_string() });
        let keeper = items
            .create(
                CreateItem {
                    item_type: holder_type.clone(),
                    title: "Holds the parent".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(held.clone()),
                    stage_id: None,
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("the holder");
        let holder_revision = keeper.current_revision_id;
        assert!(items.delete_tag(parent.id, &admin()).await.unwrap());
        assert!(items.tag(parent.id).await.unwrap().is_none());
        // The holder keeps its value, at its own revision.
        items.invalidate(keeper.id);
        let kept = items
            .load(keeper.id)
            .await
            .unwrap()
            .expect("the holder stays");
        assert_eq!(kept.fields, held);
        assert_eq!(kept.current_revision_id, holder_revision);
        let left = items.tag(child.id).await.unwrap().expect("the child stays");
        assert_eq!(left.parent_ids, vec![other.id]);
        assert_eq!(edges(app, child.id).await, set(&[other.id]));
        assert!(!items.delete_tag(parent.id, &admin()).await.unwrap());
        // The generic delete is the tag delete.
        assert!(items.delete(other.id, &admin()).await.unwrap());
        assert!(edges(app, child.id).await.is_empty());
    });
}

// =============================================================================
// Taps
// =============================================================================

/// The directory the taps fixture is loaded from.
fn taps_fixture() -> std::path::PathBuf {
    common::project_root().join("plugins").join(TAPS_PLUGIN)
}

/// Dispatch the category tag taps to `test_lifecycle_taps` in this process.
async fn connect_taps(app: &TestApp) {
    TAPS.hold().await;
    static RUNTIME: tokio::sync::OnceCell<Arc<PluginRuntime>> = tokio::sync::OnceCell::const_new();
    let runtime = RUNTIME
        .get_or_init(|| async {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
            runtime
                .load_plugin(&taps_fixture())
                .expect("build the fixture first: ./scripts/ci-build-plugins.sh");
            Arc::new(runtime)
        })
        .await
        .clone();
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(runtime);
    trovato_kernel::gather::term_taps::connect(dispatcher, services);
}

/// The calls the fixture recorded for tag `id`.
async fn term_calls(app: &TestApp, id: Uuid) -> Vec<Value> {
    let key = format!("plugin.{TAPS_PLUGIN}.t.{}", id.simple());
    let (pool, forget) = (app.db.clone(), key.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
            .bind(&forget)
            .execute(&pool)
            .await;
    });
    match SiteConfig::get_for_tenant(&app.db, &key, DEFAULT_TENANT_ID)
        .await
        .unwrap()
    {
        Some(Value::String(raw)) => serde_json::from_str::<Vec<Value>>(&raw).unwrap(),
        Some(other) => other.as_array().cloned().unwrap_or_default(),
        None => Vec::new(),
    }
}

async fn taps_of(app: &TestApp, id: Uuid) -> Vec<String> {
    term_calls(app, id)
        .await
        .iter()
        .map(|call| call["tap"].as_str().unwrap().to_string())
        .collect()
}

/// A tag item's create, edit and delete each send their category tag tap
/// once, with today's `TermEventData` built from the item; deleting a parent
/// announces each child it leaves as changed, as today's delete does.
#[test]
fn the_term_taps_fire_once_each_with_todays_payload() {
    run_test(async {
        let app = app();
        connect_taps(app).await;
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let parent = make(app, &c, "Parent", &[]).await;
        let tag = items
            .create_tag(
                NewTag {
                    description: Some("A language".to_string()),
                    slug: Some("rust".to_string()),
                    weight: Some(3),
                    ..new_tag(&c, "Rust", &[parent.id])
                },
                &admin(),
            )
            .await
            .unwrap();
        assert_eq!(taps_of(app, tag.id).await, vec!["insert"]);
        let term = &term_calls(app, tag.id).await[0]["term"];
        assert_eq!(
            *term,
            json!({
                "id": tag.id.to_string(),
                "category": c,
                "label": "Rust",
                "description": "A language",
                "slug": "rust",
                "parent_ids": [parent.id.to_string()],
                "weight": 3,
                "tenant": DEFAULT_TENANT_ID.to_string(),
            }),
            "exactly today's keys and values"
        );

        items
            .update_tag(
                tag.id,
                TagChange {
                    label: Some("Rust lang".to_string()),
                    parent_ids: Some(Vec::new()),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .unwrap()
            .expect("the tag");
        assert_eq!(taps_of(app, tag.id).await, vec!["insert", "update"]);
        let term = &term_calls(app, tag.id).await[1]["term"];
        assert_eq!(term["label"], json!("Rust lang"));
        assert_eq!(term["parent_ids"], json!([]));
        assert_eq!(term["slug"], json!("rust"));

        let child = make(app, &c, "Child", &[tag.id]).await;
        assert!(items.delete_tag(tag.id, &admin()).await.unwrap());
        assert_eq!(
            taps_of(app, tag.id).await,
            vec!["insert", "update", "delete"]
        );
        assert_eq!(
            term_calls(app, tag.id).await[2]["term"],
            json!(tag.id.to_string())
        );
        assert_eq!(taps_of(app, child.id).await, vec!["insert", "update"]);
        assert_eq!(
            term_calls(app, child.id).await[1]["term"]["parent_ids"],
            json!([])
        );
        // A refused write announces nothing.
        let _ = items
            .create_tag(
                NewTag {
                    slug: Some("child".to_string()),
                    ..new_tag(&c, "Child", &[])
                },
                &admin(),
            )
            .await
            .expect_err("the slug is taken");
        assert_eq!(taps_of(app, child.id).await, vec!["insert", "update"]);
    });
}

// =============================================================================
// Access
// =============================================================================

/// Today's answer for `operation` on the terms of `category`: what the
/// category routes, the admin screens and the owner routes decide.
async fn todays_answer(
    app: &TestApp,
    category: &Category,
    operation: &str,
    user: &UserContext,
) -> bool {
    if operation == "view" {
        return owned_vocabulary::may_view(&app.state, user, category).await;
    }
    // Today a tag is made, edited and deleted; nothing else is done to one.
    if !matches!(operation, "create" | "update" | "edit" | "delete") {
        return false;
    }
    if user.can("administer categories") {
        return true;
    }
    match category.owner() {
        None => {
            let term_permission = match operation {
                "create" => "create category terms",
                "update" | "edit" => "edit category terms",
                "delete" => "delete category terms",
                _ => return false,
            };
            user.can(term_permission)
        }
        Some((owner_type, owner_id)) => {
            let owners = owned_vocabulary::owners_of(app.state.plugin_runtime());
            let Some(owner) = owners.iter().find(|o| o.decl.owner_type == owner_type) else {
                return false;
            };
            matches!(
                owned_vocabulary::check_access(&app.state, owner, owner_id, user).await,
                OwnerAccess::Granted { .. }
            )
        }
    }
}

/// A club of `test_owned_vocabulary` whose slug is its id, managed by
/// `manager`; removed when the test ends.
async fn club(app: &TestApp, manager: Uuid) -> String {
    let id = format!("bg11p12club{}", suffix());
    let (pool, owned) = (app.db.clone(), id.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tov_manager WHERE club_id = $1",
            "DELETE FROM tov_club WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    sqlx::query("INSERT INTO tov_club (slug, id, name) VALUES ($1, $1, 'Club')")
        .bind(&id)
        .execute(&app.db)
        .await
        .expect("a club");
    sqlx::query("INSERT INTO tov_manager (club_id, user_id) VALUES ($1, $2)")
        .bind(&id)
        .bind(manager)
        .execute(&app.db)
        .await
        .unwrap();
    id
}

/// Every case of today's category rule gives the same answer on a tag item,
/// for a site-wide category and an owned one, whose owner plugin is asked;
/// and the content grants (`view any content`, `edit any content`, `{op} any
/// {type}`) never reach a tag item.
#[test]
fn the_tag_rule_is_todays_category_rule() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let manager = holder(&["access content"]);
        let club_id = club(app, manager.id).await;
        let site_wide = category(app, 0, None).await;
        let owned = category(app, 0, Some((CLUB, &club_id))).await;
        let viewers = [
            ("anonymous", visitor(&[])),
            (
                "anonymous with access content",
                visitor(&["access content"]),
            ),
            ("signed in", holder(&["access content"])),
            ("administer categories", holder(&["administer categories"])),
            (
                "the term permissions",
                holder(&[
                    "create category terms",
                    "edit category terms",
                    "delete category terms",
                ]),
            ),
            ("the owner's permission", holder(&[ALL_CLUBS])),
            ("the club's manager", manager.clone()),
            (
                "every content grant",
                holder(&[
                    "access content",
                    "view any content",
                    "edit any content",
                    "delete any content",
                    "create content",
                    "create tag content",
                    "edit any tag content",
                    "delete any tag content",
                    "bypass group access",
                ]),
            ),
        ];
        for c in [&site_wide, &owned] {
            let category = Category::find_by_id(&app.db, c).await.unwrap().unwrap();
            let tag = make(app, c, "Rule", &[]).await;
            let item = items.load(tag.id).await.unwrap().expect("the tag item");
            for (who, user) in &viewers {
                for op in ["view", "update", "edit", "delete", "publish"] {
                    let today = todays_answer(app, &category, op, user).await;
                    let now = items.check_access(&item, op, user).await.unwrap();
                    assert_eq!(now, today, "{who} {op} on a tag of {c}");
                }
                let today = todays_answer(app, &category, "create", user).await;
                let made = items.create_tag(new_tag(c, "Made", &[]), user).await;
                match made {
                    Ok(made) => {
                        assert!(today, "{who} created a tag of {c}");
                        items.delete_tag(made.id, &admin()).await.unwrap();
                    }
                    Err(e) => {
                        assert!(!today, "{who} was refused a tag of {c}: {e:#}");
                        assert_eq!(e.downcast_ref::<TagRefused>(), Some(&TagRefused::Denied));
                    }
                }
            }
        }
        // The content grants alone open nothing on an owned category.
        let category = Category::find_by_id(&app.db, &owned)
            .await
            .unwrap()
            .unwrap();
        let tag = make(app, &owned, "Closed", &[]).await;
        let item = items.load(tag.id).await.unwrap().unwrap();
        let content = &viewers[7].1;
        for op in ["view", "update", "delete"] {
            assert!(
                !items.check_access(&item, op, content).await.unwrap(),
                "{op}"
            );
            assert!(!todays_answer(app, &category, op, content).await);
        }
    });
}

// =============================================================================
// Listings and stages
// =============================================================================

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A published tag item is in no listing, feed, search, Pagefind document,
/// sitemap, dashboard count or API list of content, for a visitor or for the
/// administrator who made it.
#[test]
fn a_tag_item_is_in_no_listing() {
    run_test(async {
        let app = app();
        let (name, cookies) = common::owned_login(app, "bg11p12", true).await;
        let me = common::user_id_of(app, &name).await;
        let writer = UserContext::administrator(me, vec!["administer site".to_string()]);
        let c = category(app, 0, None).await;
        let marker = format!("zq{}", suffix());
        let tag = app
            .state
            .items()
            .create_tag(
                NewTag {
                    description: Some(format!("{marker} description")),
                    ..new_tag(&c, &format!("{marker} label"), &[])
                },
                &writer,
            )
            .await
            .unwrap();
        let id = tag.id.to_string();
        // Its author the viewer, as content's is: the dashboard's own items
        // would list it but for their kind filter.
        sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
            .bind(tag.id)
            .bind(me)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(tag.id);
        // And beside it a page of content with a marker of its own, which the
        // pages that list content show: each page read is one that lists.
        let control_title = format!("zc{}control", suffix());
        let control = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "page".to_string(),
                    title: control_title.clone(),
                    author_id: me,
                    status: Some(1),
                    promote: Some(1),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: None,
                    language: Some("en".to_string()),
                    log: None,
                },
                &writer,
            )
            .await
            .expect("the control page");
        let (pool, made) = (app.db.clone(), control.id);
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(made)
                .execute(&pool)
                .await;
        });
        // The search page shows what was asked for: the label and description
        // are the marker and a word more.
        let (label, description) = (format!("{marker} label"), format!("{marker} description"));
        let shown =
            |body: &str| body.contains(&id) || body.contains(&label) || body.contains(&description);

        let (_, sitemap) = get(app, "", "/sitemap.xml").await;
        let mut pages = vec![
            "/".to_string(),
            "/blog/feed.xml".to_string(),
            "/sitemap.xml".to_string(),
            format!("/search?q={marker}"),
            format!("/api/v1/search?q={marker}"),
            "/api/v1/items?per_page=100".to_string(),
            "/api/v1/items?type=tag&per_page=100".to_string(),
            "/api/v1/items/tag".to_string(),
            format!("/admin/content?q={marker}"),
            "/admin/content?type=tag".to_string(),
            "/admin/content".to_string(),
            "/admin".to_string(),
        ];
        pages.extend(common::sitemap_chunk_paths(&sitemap));
        // Each page answers, so its body is the listing: a page that failed
        // would show no tag either.
        let mut failed = Vec::new();
        for (viewer, admin_pages) in [("", false), (cookies.as_str(), true)] {
            for uri in pages
                .iter()
                .filter(|uri| admin_pages || !uri.starts_with("/admin"))
            {
                let (status, body) = get(app, viewer, uri).await;
                if !status.is_success() {
                    failed.push(format!("{uri} {status} signed in {admin_pages}"));
                }
                assert!(!shown(&body), "{uri} shows a tag item: {body}");
            }
        }
        assert!(failed.is_empty(), "pages that did not answer: {failed:?}");
        // The pages that list the viewer's content show the control page.
        for uri in [
            "/admin".to_string(),
            format!("/admin/content?q={control_title}"),
        ] {
            let (status, body) = get(app, &cookies, &uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(
                body.contains(&control_title),
                "{uri} lists no content: {body}"
            );
        }
        // The `tag` type has no page (`has_page` off): a visitor is answered 404,
        // as for any such type (an administrator sees it with a warning, B306).
        let (status, _) = get(app, "", &format!("/item/{id}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a tag item has no page");

        let documents = trovato_kernel::cron::indexable_documents(&app.db, app.state.items())
            .await
            .unwrap();
        assert!(
            documents.iter().all(|d| !shown(&format!("{d:?}"))),
            "a Pagefind document of a tag item"
        );
        let vector: String =
            sqlx::query_scalar("SELECT search_vector::text FROM item WHERE id = $1")
                .bind(tag.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(
            vector.is_empty(),
            "a tag item has no search entry: {vector}"
        );

        // The dashboard's counts of the author's own items leave it out: the
        // control page is all they hold.
        let (status, dashboard) = get(app, &cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!shown(&dashboard), "the dashboard lists a tag");
        let counted: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM item WHERE author_id = $1 AND {}",
            trovato_kernel::content::kind::listable_predicate()
        )))
        .bind(me)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(counted, 1, "the dashboard's count of the viewer's items");
        let types: Vec<String> = app
            .state
            .content_types()
            .list_all()
            .await
            .into_iter()
            .map(|t| t.machine_name)
            .collect();
        assert!(!types.contains(&"tag".to_string()), "{types:?}");
    });
}

/// Tag items are Live only: none is made in a stage, and none is saved in one.
#[test]
fn a_tag_item_in_a_stage_is_refused() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let tag = make(app, &c, "Live", &[]).await;
        let stage = common::create_test_stage(app, "bg11p12").await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM url_alias WHERE stage_id = $1",
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });
        let change = UpdateItem {
            title: Some("staged".to_string()),
            status: None,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        assert_eq!(
            live_only(
                items
                    .update_in_stage(tag.id, change.clone(), stage, &admin())
                    .await
            ),
            LiveOnly {
                kind: "tag".to_string()
            }
        );
        assert_eq!(
            live_only(
                items
                    .update(
                        tag.id,
                        UpdateItem {
                            stage_id: Some(stage),
                            ..change
                        },
                        &admin()
                    )
                    .await
            ),
            LiveOnly {
                kind: "tag".to_string()
            }
        );
        let staged = items
            .create(
                CreateItem {
                    item_type: tag_kind::TAG_TYPE.to_string(),
                    title: "staged".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(stage),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await;
        assert_eq!(
            live_only(staged),
            LiveOnly {
                kind: "tag".to_string()
            },
            "a tag item made in a stage"
        );
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item WHERE stage_id = $1 AND kind = 2")
                .bind(stage)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(stored, 0);
        assert_eq!(
            items.tag(tag.id).await.unwrap().map(|t| t.label),
            Some("Live".to_string())
        );
    });
}

/// A generic create names no category, so it makes no tag; and a tag item
/// written by another writer of item rows (an import) without a category, or
/// with a parent the rules refuse, is refused by the same row effects.
#[test]
fn every_writer_of_a_tag_row_follows_the_same_rules() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        assert_eq!(
            refusal(
                items
                    .create(
                        CreateItem {
                            item_type: tag_kind::TAG_TYPE.to_string(),
                            title: "no category".to_string(),
                            author_id: Uuid::nil(),
                            status: Some(1),
                            promote: Some(0),
                            sticky: Some(0),
                            fields: Some(json!({})),
                            stage_id: None,
                            language: Some("en".to_string()),
                            log: None,
                        },
                        &admin(),
                    )
                    .await
            ),
            TagRefused::NoCategory
        );

        // The row effects every writer calls judge the parent field of a
        // tag row, whatever wrote it.
        let flat = category(app, 0, None).await;
        let root = make(app, &flat, "Root", &[]).await;
        let other = make(app, &flat, "Other", &[]).await;
        let mut tx = app.db.begin().await.unwrap();
        let fields = json!({ "weight": 0, "parent": [root.id.to_string()] });
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(other.id)
            .bind(&fields)
            .execute(&mut *tx)
            .await
            .unwrap();
        let old = json!({ "weight": 0 });
        let refused = trovato_kernel::content::item_write::apply_row_effects(
            &mut tx,
            Some(trovato_kernel::content::item_write::ItemRow {
                id: other.id,
                item_type: tag_kind::TAG_TYPE,
                fields: &old,
                menu: None,
            }),
            Some(trovato_kernel::content::item_write::ItemRow {
                id: other.id,
                item_type: tag_kind::TAG_TYPE,
                fields: &fields,
                menu: None,
            }),
            trovato_kernel::content::item_write::WriteStage::Row,
        )
        .await;
        assert_eq!(
            field_error(refused),
            ("parent".to_string(), tag_kind::FLAT.to_string())
        );
        tx.rollback().await.unwrap();
        assert!(edges(app, other.id).await.is_empty());
    });
}

// =============================================================================
// Review regressions
// =============================================================================

/// The `parent` field a child holds, as its ids.
async fn parent_field(app: &TestApp, id: Uuid) -> Value {
    sqlx::query_scalar::<_, Value>(
        "SELECT COALESCE(fields->'parent', '[]'::jsonb) FROM item WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// A translation of a tag is an edit of the tag, and is told as one: by
/// `tap_categories_term_update`, once for a save and once for a removal, with
/// the tag as it is stored.
#[test]
fn a_tags_translation_is_told_as_an_update_of_the_tag() {
    run_test(async {
        let app = app();
        connect_taps(app).await;
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let tag = make(app, &c, "Sea", &[]).await;
        items
            .translate(tag.id, "it", "Mare", &json!({}), &admin())
            .await
            .expect("translate the tag");
        assert_eq!(taps_of(app, tag.id).await, vec!["insert", "update"]);
        let term = &term_calls(app, tag.id).await[1]["term"];
        assert_eq!(term["label"], json!("Sea"));
        assert!(
            items
                .withdraw_translation(tag.id, "it", &admin())
                .await
                .unwrap()
        );
        assert_eq!(
            taps_of(app, tag.id).await,
            vec!["insert", "update", "update"]
        );
    });
}

/// A tag's translations go with it, from the database and from this server's
/// memory.
#[test]
fn a_deleted_tags_translations_are_gone_at_once() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let tag = make(app, &c, "Sea", &[]).await;
        let words = json!({ "description": { "value": "Acqua", "format": "plain_text" } });
        items
            .translate(tag.id, "it", "Mare", &words, &admin())
            .await
            .expect("translate the tag");
        let translation: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE host_id = $1 AND kind = 8")
                .bind(tag.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(items.load(translation).await.unwrap().is_some());
        assert!(items.delete_tag(tag.id, &admin()).await.unwrap());
        assert!(items.load(translation).await.unwrap().is_none());
    });
}

/// A parent deleted by any path, the model's delete that config import and
/// `trovato import` use included, leaves its children's `parent` field in step
/// with their edges, whatever shape the field held the parent in; and an edit
/// of a child that names no parents after that is not refused.
#[test]
fn every_delete_of_a_parent_leaves_its_childrens_field_in_step() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let p = make(app, &c, "P", &[]).await;
        let q = make(app, &c, "Q", &[]).await;
        let child = make(app, &c, "Child", &[p.id, q.id]).await;
        // The field may hold a parent as a reference object.
        sqlx::query(
            "UPDATE item SET fields = jsonb_set(fields, '{parent}', \
             jsonb_build_array(jsonb_build_object('target_id', $2::text), $3::text)) WHERE id = $1",
        )
        .bind(child.id)
        .bind(p.id.to_string())
        .bind(q.id.to_string())
        .execute(&app.db)
        .await
        .unwrap();
        assert!(
            trovato_kernel::models::Item::delete(&app.db, p.id)
                .await
                .unwrap()
        );
        assert_eq!(parent_field(app, child.id).await, json!([q.id.to_string()]));
        assert_eq!(edges(app, child.id).await, set(&[q.id]));
        let edited = items
            .update_tag(
                child.id,
                TagChange {
                    label: Some("Child edited".to_string()),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .expect("an edit after the parent went")
            .expect("the tag");
        assert_eq!(edited.parent_ids, vec![q.id]);
        // The last parent gone, the field goes too.
        assert!(items.delete_tag(q.id, &admin()).await.unwrap());
        assert_eq!(parent_field(app, child.id).await, json!([]));
        assert!(edges(app, child.id).await.is_empty());
    });
}

/// Tags made at once with no slug each get one of their own: the free slug is
/// chosen under the category's lock.
#[test]
fn tags_made_at_once_get_distinct_slugs() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let who = admin();
        let make_one = || items.create_tag(new_tag(&c, "News", &[]), &who);
        let (m1, m2, m3, m4, m5, m6) = tokio::join!(
            make_one(),
            make_one(),
            make_one(),
            make_one(),
            make_one(),
            make_one()
        );
        let made = [m1, m2, m3, m4, m5, m6];
        let slugs: BTreeSet<String> = made
            .into_iter()
            .map(|m| m.expect("made").slug.expect("a slug"))
            .collect();
        let wanted: BTreeSet<String> = ["news", "news-1", "news-2", "news-3", "news-4", "news-5"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(slugs, wanted);
    });
}

/// A generic edit of a tag at a revision another edit replaced is refused, as
/// any item's is.
#[test]
fn a_tag_edit_at_a_replaced_revision_is_refused() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let tag = make(app, &c, "First", &[]).await;
        let first: Uuid = sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
            .bind(tag.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let change = |title: &str| UpdateItem {
            title: Some(title.to_string()),
            status: None,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        items
            .update(tag.id, change("Second"), &admin())
            .await
            .unwrap()
            .expect("the tag");
        let stale = items
            .update_expecting(tag.id, change("Third"), first, &admin())
            .await
            .expect_err("refused");
        assert!(
            stale
                .downcast_ref::<trovato_kernel::models::item::RevisionChanged>()
                .is_some(),
            "{stale:#}"
        );
        assert_eq!(items.tag(tag.id).await.unwrap().unwrap().label, "Second");
    });
}

/// A weight an import stored with a fraction keeps its place in the order,
/// page after page.
#[test]
fn a_fractional_weight_keeps_its_place_in_the_pages() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let a = items
            .create_tag(
                NewTag {
                    weight: Some(1),
                    ..new_tag(&c, "A", &[])
                },
                &admin(),
            )
            .await
            .unwrap();
        let b = make(app, &c, "B", &[]).await;
        let d = items
            .create_tag(
                NewTag {
                    weight: Some(2),
                    ..new_tag(&c, "D", &[])
                },
                &admin(),
            )
            .await
            .unwrap();
        sqlx::query("UPDATE item SET fields = jsonb_set(fields, '{weight}', '1.5') WHERE id = $1")
            .bind(b.id)
            .execute(&app.db)
            .await
            .unwrap();
        let mut seen = Vec::new();
        let mut after = None;
        for _ in 0..10 {
            let page = items.tags_in_order(&c, after.as_ref(), 1).await.unwrap();
            seen.extend(page.tags.iter().map(|t| t.id));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, vec![a.id, b.id, d.id]);
    });
}

/// The config export of items holds no tag item: it could not be imported
/// back without its category.
#[test]
fn the_config_export_holds_no_tag_item() {
    run_test(async {
        use trovato_kernel::config_storage::{ConfigStorage, DirectConfigStorage, entity_types};
        let app = app();
        let c = category(app, 0, None).await;
        let tag = make(app, &c, "Exported", &[]).await;
        let storage = DirectConfigStorage::new(app.db.clone());
        let listed = storage.list(entity_types::ITEM, None).await.unwrap();
        assert!(
            listed.iter().all(|e| e.id() != tag.id.to_string()),
            "a tag item is in the config export"
        );
    });
}

// =============================================================================
// Writes judged as every write
// =============================================================================

/// A club of `test_owned_vocabulary` whose route key, its slug, is not its
/// id, managed by `manager`; removed when the test ends. Returns the slug and
/// the id.
async fn club_with_slug(app: &TestApp, manager: Uuid) -> (String, String) {
    let id = format!("bg11p12club{}", suffix());
    let slug = format!("bg11p12-route-{}", suffix());
    let (pool, owned) = (app.db.clone(), id.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tov_manager WHERE club_id = $1",
            "DELETE FROM tov_club WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    sqlx::query("INSERT INTO tov_club (slug, id, name) VALUES ($1, $2, 'Club')")
        .bind(&slug)
        .bind(&id)
        .execute(&app.db)
        .await
        .expect("a club");
    sqlx::query("INSERT INTO tov_manager (club_id, user_id) VALUES ($1, $2)")
        .bind(&id)
        .bind(manager)
        .execute(&app.db)
        .await
        .unwrap();
    (slug, id)
}

/// The manager of a club whose route key is not its id administers the
/// club's category through that key, as on the owner route today: they make,
/// edit and delete its tag items with it; a stranger with the same key is
/// refused, and so is a writer who names no route key, whose owner the plugin
/// cannot find by the stored id.
#[test]
fn an_owned_category_is_written_through_its_owner_route_key() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let manager = holder(&["access content"]);
        let (slug, club_id) = club_with_slug(app, manager.id).await;
        let c = category(app, 0, Some((CLUB, &club_id))).await;
        // Today's owner route admits the manager by the slug, for the club.
        let owners = owned_vocabulary::owners_of(app.state.plugin_runtime());
        let owner = owners
            .iter()
            .find(|o| o.decl.owner_type == CLUB)
            .expect("the club owner");
        assert_eq!(
            owned_vocabulary::check_access(&app.state, owner, &slug, &manager).await,
            OwnerAccess::Granted {
                owner_id: club_id.clone()
            }
        );

        let keyed = |label: &str| NewTag {
            owner_key: Some(slug.clone()),
            ..new_tag(&c, label, &[])
        };
        let tag = items
            .create_tag(keyed("Made by the manager"), &manager)
            .await
            .expect("the manager makes a tag through the route key");
        let edited = items
            .update_tag(
                tag.id,
                TagChange {
                    label: Some("Edited by the manager".to_string()),
                    owner_key: Some(slug.clone()),
                    ..Default::default()
                },
                &manager,
            )
            .await
            .expect("the manager edits it")
            .expect("the tag");
        assert_eq!(edited.label, "Edited by the manager");

        // Without the key the plugin is asked for the stored id, which names
        // no club on its routes.
        assert_eq!(
            refusal(items.create_tag(new_tag(&c, "No key", &[]), &manager).await),
            TagRefused::Denied
        );
        assert_eq!(
            refusal(items.delete_tag(tag.id, &manager).await),
            TagRefused::Denied
        );
        let stranger = holder(&["access content"]);
        assert_eq!(
            refusal(items.create_tag(keyed("Stranger"), &stranger).await),
            TagRefused::Denied
        );
        assert_eq!(
            refusal(
                items
                    .delete_tag_through(tag.id, Some(&slug), &stranger)
                    .await
            ),
            TagRefused::Denied
        );
        assert!(
            items
                .delete_tag_through(tag.id, Some(&slug), &manager)
                .await
                .expect("the manager deletes it")
        );
        assert!(items.tag(tag.id).await.unwrap().is_none());
    });
}

/// A tag type of the test's own, of kind tag, with the `tag` type's fields and
/// `field_secret`, whose edit is limited to `edit field <type> field_secret`;
/// removed when the test ends, after the category whose `tag_type` it is.
async fn tag_type_with_a_secret(app: &TestApp) -> String {
    let name = format!("bg11p12t_{}", suffix());
    let (pool, owned) = (app.db.clone(), name.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&owned)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&owned)
            .execute(&pool)
            .await;
    });
    let settings = json!({
        "has_page": false,
        "fields": [
            {"field_name": "description", "field_type": "TextLong", "label": "Description",
             "required": false, "cardinality": 1, "settings": {}},
            {"field_name": "weight", "field_type": "Integer", "label": "Weight",
             "required": false, "cardinality": 1, "settings": {}},
            {"field_name": "slug", "field_type": {"Text": {"max_length": 128}}, "label": "Slug",
             "required": false, "cardinality": 1, "settings": {}},
            {"field_name": "parent", "field_type": {"RecordReference": name.clone()},
             "label": "Parents", "required": false, "cardinality": -1,
             "settings": {"system": true}},
            {"field_name": "field_secret", "field_type": {"Text": {"max_length": null}},
             "label": "Secret", "required": false, "cardinality": 1,
             "settings": {"access": {"edit": true}}}
        ]
    });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, \
         settings, kind) VALUES ($1, 'Secret tag', '', TRUE, 'Label', 'core', $2, 'tag')",
    )
    .bind(&name)
    .bind(&settings)
    .execute(&app.db)
    .await
    .expect("a tag type of the test's own");
    name
}

/// A term editor's edit of a tag item keeps the fields they may not edit as
/// they are stored: they cannot change one, and leaving it out of the
/// submission does not remove it, as for every item.
#[test]
fn a_tag_edit_keeps_the_fields_its_writer_may_not_edit() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let tag_type = tag_type_with_a_secret(app).await;
        let c = category(app, 0, None).await;
        sqlx::query("UPDATE category SET tag_type = $2 WHERE id = $1")
            .bind(&c)
            .bind(&tag_type)
            .execute(&app.db)
            .await
            .unwrap();
        let tag = make(app, &c, "Guarded", &[]).await;
        let with = |fields: Value| UpdateItem {
            title: None,
            status: None,
            promote: None,
            sticky: None,
            fields: Some(fields),
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        items
            .update(
                tag.id,
                with(json!({ "weight": 0, "field_secret": "kept" })),
                &admin(),
            )
            .await
            .unwrap()
            .expect("the tag");
        let editor = holder(&["edit category terms"]);
        let changed = items
            .update(
                tag.id,
                with(json!({ "weight": 0, "field_secret": "changed" })),
                &editor,
            )
            .await
            .expect_err("a field the editor may not edit");
        assert!(
            matches!(
                changed.downcast_ref::<trovato_kernel::content::WriteDenied>(),
                Some(trovato_kernel::content::WriteDenied::Fields(f)) if f == &vec!["field_secret".to_string()]
            ),
            "{changed:#}"
        );
        let saved = items
            .update(tag.id, with(json!({ "weight": 3 })), &editor)
            .await
            .expect("an edit of the editor's own fields")
            .expect("the tag");
        assert_eq!(saved.fields["field_secret"], json!("kept"));
        assert_eq!(items.tag(tag.id).await.unwrap().unwrap().weight, 3);
    });
}

/// A managed file someone else uploaded and nothing holds yet, removed when
/// the test ends: its `local://` address.
async fn someone_elses_upload(app: &TestApp, owner: Uuid) -> String {
    let id = Uuid::now_v7();
    let uri = format!("local://bg11p12-{}.txt", suffix());
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed, tenant_id) VALUES ($1, $2, 'notes.txt', $3, 'text/plain', 5, 0, \
         $4, $4, $5)",
    )
    .bind(id)
    .bind(owner)
    .bind(&uri)
    .bind(chrono::Utc::now().timestamp())
    .bind(DEFAULT_TENANT_ID)
    .execute(&app.db)
    .await
    .expect("an upload");
    uri
}

/// A term writer who may not view a file cannot attach it to a tag item, in
/// a new tag's description or an edit's, as no writer can to any item.
#[test]
fn a_tag_write_attaches_no_file_its_writer_may_not_view() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let (name, _) = common::owned_login(app, "bg11p12f", false).await;
        let uploader = common::user_id_of(app, &name).await;
        let uri = someone_elses_upload(app, uploader).await;
        let c = category(app, 0, None).await;
        let writer = holder(&["create category terms", "edit category terms"]);
        let attached = NewTag {
            description: Some(format!("See {uri}")),
            ..new_tag(&c, "Attached", &[])
        };
        let refused = items
            .create_tag(attached, &writer)
            .await
            .expect_err("someone else's upload");
        assert!(
            matches!(
                refused.downcast_ref::<trovato_kernel::content::WriteDenied>(),
                Some(trovato_kernel::content::WriteDenied::Files)
            ),
            "{refused:#}"
        );
        let tag = items
            .create_tag(new_tag(&c, "Plain", &[]), &writer)
            .await
            .expect("a tag with no file");
        let refused = items
            .update_tag(
                tag.id,
                TagChange {
                    description: Some(format!("See {uri}")),
                    ..Default::default()
                },
                &writer,
            )
            .await
            .expect_err("someone else's upload");
        assert!(
            matches!(
                refused.downcast_ref::<trovato_kernel::content::WriteDenied>(),
                Some(trovato_kernel::content::WriteDenied::Files)
            ),
            "{refused:#}"
        );
        assert_eq!(items.tag(tag.id).await.unwrap().unwrap().description, None);
    });
}

/// A config import that writes a stored tag locks its category before the
/// tag's row, as an edit through `ItemService` does: while an edit holds the
/// category, the import waits for it without holding the row the edit locks
/// next, so neither waits for the other.
#[test]
fn a_config_import_of_a_tag_locks_its_category_before_its_row() {
    run_test(async {
        use trovato_kernel::config_storage::{
            ConfigEntity, ConfigItem, ConfigStorage, DirectConfigStorage,
        };
        let app = app();
        let c = category(app, 2, None).await;
        let root = make(app, &c, "Root", &[]).await;
        let tag = make(app, &c, "Moved", &[]).await;

        // What an edit takes first: the category.
        let mut edit = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM category WHERE id = $1 FOR NO KEY UPDATE")
            .bind(&c)
            .execute(&mut *edit)
            .await
            .unwrap();
        let item: ConfigItem = serde_json::from_value(json!({
            "id": tag.id,
            "type": tag_kind::TAG_TYPE,
            "title": "Moved",
            "fields": { "weight": 0, "parent": [root.id.to_string()] },
        }))
        .unwrap();
        let storage = DirectConfigStorage::new(app.db.clone());
        let import = tokio::spawn(async move { storage.save(&ConfigEntity::Item(item)).await });
        // Until the import waits on a lock: the category's, with the fix.
        let mut waiting = false;
        for _ in 0..2000 {
            // Another backend waiting for this transaction to end: a row
            // lock it holds.
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks l \
                 WHERE l.locktype = 'transactionid' AND NOT l.granted \
                   AND l.transactionid = (SELECT h.transactionid FROM pg_locks h \
                       WHERE h.pid = pg_backend_pid() AND h.locktype = 'transactionid' \
                         AND h.granted LIMIT 1)",
            )
            .fetch_one(&mut *edit)
            .await
            .unwrap();
            if n > 0 {
                waiting = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(waiting, "the import waits on the edit's lock");
        // The edit's next lock, the tag's own row, is free.
        let row = sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(tag.id)
            .execute(&mut *edit)
            .await;
        assert!(row.is_ok(), "the import holds the tag's row: {row:?}");
        edit.rollback().await.unwrap();
        import
            .await
            .unwrap()
            .expect("the import, once the edit is done");
        assert_eq!(edges(app, tag.id).await, set(&[root.id]));
    });
}

/// Deleting a parent records each child's new parents as a version, made
/// current: the child's current revision holds what its row holds, and an
/// edit expecting the revision from before the delete is refused.
#[test]
fn a_parent_deleted_leaves_each_child_at_a_revision_of_its_own() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 2, None).await;
        let p = make(app, &c, "P", &[]).await;
        let q = make(app, &c, "Q", &[]).await;
        let child = make(app, &c, "Child", &[p.id, q.id]).await;
        let before: Uuid = sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
            .bind(child.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(items.delete_tag(p.id, &admin()).await.unwrap());
        let (live, current): (Value, Value) = sqlx::query_as(
            "SELECT i.fields, r.fields FROM item i \
             JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
        )
        .bind(child.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(live, current, "the current revision holds the row's fields");
        assert_eq!(live["parent"], json!([q.id.to_string()]));
        let stale = items
            .update_expecting(
                child.id,
                UpdateItem {
                    title: Some("Stale".to_string()),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                before,
                &admin(),
            )
            .await
            .expect_err("an edit of the revision before the delete");
        assert!(
            stale
                .downcast_ref::<trovato_kernel::models::item::RevisionChanged>()
                .is_some(),
            "{stale:#}"
        );
    });
}

/// A label taken by more than a hundred tags of a category still gives the
/// next tag a slug: the first free number, however high, as a tag of
/// `category_tag` gets one.
#[test]
fn a_slug_is_found_past_a_hundred_taken() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let mut last = None;
        for _ in 0..102 {
            last = Some(make(app, &c, "Same", &[]).await);
        }
        assert_eq!(
            last.unwrap().slug.as_deref(),
            Some("same-101"),
            "the 102nd tag of one label"
        );
        let taken: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT fields->>'slug') FROM item WHERE category_id = $1",
        )
        .bind(&c)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(taken, 102);
        assert_eq!(
            items.tags_by_prefix(&c, "same", 500).await.unwrap().len(),
            102
        );
    });
}

/// Weights an import stored with more digits than a float holds keep their
/// order through the pages: a one tag page never repeats a tag or skips one.
#[test]
fn a_weight_past_a_floats_precision_keeps_its_place_in_the_pages() {
    run_test(async {
        let app = app();
        let items = app.state.items();
        let c = category(app, 0, None).await;
        let mut made = Vec::new();
        for (label, weight) in [
            ("C", "1.0000000000000003"),
            ("A", "1.0000000000000001"),
            ("B", "1.0000000000000002"),
            ("D", "1"),
        ] {
            let tag = make(app, &c, label, &[]).await;
            sqlx::query(
                "UPDATE item SET fields = jsonb_set(fields, '{weight}', $2::text::jsonb) \
                 WHERE id = $1",
            )
            .bind(tag.id)
            .bind(weight)
            .execute(&app.db)
            .await
            .unwrap();
            made.push((weight, label, tag.id));
        }
        let mut seen = Vec::new();
        let mut after = None;
        for _ in 0..10 {
            let page = items.tags_in_order(&c, after.as_ref(), 1).await.unwrap();
            seen.extend(page.tags.iter().map(|t| t.label.clone()));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, vec!["D", "A", "B", "C"], "each once, in order");
    });
}
