// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Menu parent changes one at a time (BG15 part 19).
//!
//! Every write of a menu link item locks its menu's row before any item row,
//! and then checks, under that lock, what the write would leave: no link that
//! is its own ancestor, no link deeper than the menu's `max_depth` (a top link
//! is at depth 1, and a moved link takes the links under it along), and no
//! more than 10,000 links in one menu. So two writes that overlap are checked
//! one after the other, each against what the other committed.
//!
//! The concurrent tests hold both writes at a barrier once each has read the
//! parent it names and before its transaction begins, so both have passed the
//! checks made outside the lock. With the lock switched off (a test only
//! switch, which also holds both writes once they have checked and before they
//! commit) the same two writes store a loop: the lock is what refuses one.
//!
//! Every test makes a site of its own on the `host` mode app and works in its
//! scope, so what it makes goes with the site.
//!
//! Requires Postgres and Redis.

mod common;

use std::sync::Arc;

use common::own_site::{OwnSite, host_app, own_site};
use common::run_test;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Barrier;
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::content::item_checks::test_hooks;
use trovato_kernel::content::menu_link_kind::NewMenuLink;
use trovato_kernel::models::menu::Menu;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{Item, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// =============================================================================
// Fixture
// =============================================================================

/// The most links a menu holds.
const MAX_LINKS: i64 = 10_000;

/// A site of the test's own and its owner, who may change its menus.
struct Site {
    own: OwnSite,
    owner: Uuid,
}

async fn site(label: &str) -> Arc<Site> {
    let app = host_app();
    let own = own_site(label).await;
    let owner: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
            .bind(own.tenant)
            .fetch_one(&app.db)
            .await
            .expect("the site's owner");
    Arc::new(Site { own, owner })
}

fn pool() -> &'static PgPool {
    &host_app().db
}

impl Site {
    /// What the owner of the site holds that matters here.
    fn user(&self) -> UserContext {
        UserContext::authenticated(
            self.owner,
            vec![
                "access content".to_string(),
                "administer site menus".to_string(),
            ],
        )
    }

    /// Make an empty menu of the site, `max_depth` levels deep.
    async fn menu(&self, name: &str, max_depth: i32) {
        let mut menu = Menu::named(name, name);
        menu.max_depth = max_depth;
        let made = self
            .own
            .within(async { menu.insert(pool()).await })
            .await
            .expect("make a menu");
        assert!(made, "the menu {name} is new");
    }

    /// Make a link in `menu`, under `parent`.
    async fn try_link(
        &self,
        menu: &str,
        title: &str,
        parent: Option<Uuid>,
    ) -> anyhow::Result<Item> {
        let mut new = NewMenuLink::new(menu, title, json!({ "uri": "/x" }));
        new.parent = parent;
        self.own
            .within(host_app().state.items().create_menu_link(new, &self.user()))
            .await
    }

    async fn link(&self, menu: &str, title: &str, parent: Option<Uuid>) -> Uuid {
        self.try_link(menu, title, parent)
            .await
            .expect("make a link")
            .id
    }

    /// The edit that puts link `id` under `parent`, built from its stored
    /// fields as an editor's form would be.
    async fn move_edit(&self, id: Uuid, parent: Option<Uuid>) -> UpdateItem {
        let mut fields = stored_fields(id).await;
        match parent {
            Some(parent) => fields["parent"] = json!(parent),
            None => {
                fields.as_object_mut().expect("a map").remove("parent");
            }
        }
        edit(fields)
    }

    async fn update(&self, id: Uuid, change: UpdateItem) -> anyhow::Result<Option<Item>> {
        let items = Arc::clone(host_app().state.items());
        items.invalidate(id);
        self.own
            .within(items.update(id, change, &self.user()))
            .await
    }

    async fn move_to(&self, id: Uuid, parent: Option<Uuid>) -> anyhow::Result<Option<Item>> {
        let change = self.move_edit(id, parent).await;
        self.update(id, change).await
    }

    async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let items = Arc::clone(host_app().state.items());
        items.invalidate(id);
        self.own.within(items.delete(id, &self.user())).await
    }

    /// Write `count` links at the top of `menu` in one statement.
    async fn fill(&self, menu: &str, count: i64) {
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                               fields, tenant_id, menu_name) \
             SELECT gen_random_uuid(), 'menu_link', 'Link ' || n, 1, $1, 0, 0, $2, \
                    jsonb_build_object('link', jsonb_build_object('uri', '/x'), 'weight', n), \
                    $3, $4 \
             FROM generate_series(1, $5) n",
        )
        .bind(self.owner)
        .bind(LIVE_STAGE_ID)
        .bind(self.own.tenant)
        .bind(menu)
        .bind(count)
        .execute(pool())
        .await
        .expect("fill a menu");
    }

    async fn count(&self, menu: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM item WHERE tenant_id = $1 AND menu_name = $2 AND kind = 7",
        )
        .bind(self.own.tenant)
        .bind(menu)
        .fetch_one(pool())
        .await
        .expect("count the links")
    }
}

/// An edit that replaces the fields with `fields`.
fn edit(fields: Value) -> UpdateItem {
    let mut change: UpdateItem = serde_json::from_value(json!({})).expect("an empty edit");
    change.fields = Some(fields);
    change
}

async fn stored_fields(id: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(pool())
        .await
        .expect("read the link")
}

/// The link `id` is stored under.
async fn parent_of(id: Uuid) -> Option<Uuid> {
    stored_fields(id)
        .await
        .get("parent")
        .and_then(Value::as_str)
        .map(|s| s.parse().expect("a parent id"))
}

/// Set link `id`'s parent by SQL, past every check.
async fn force_parent(id: Uuid, parent: Uuid) {
    sqlx::query(
        "UPDATE item SET fields = jsonb_set(fields, '{parent}', to_jsonb($2::text)) WHERE id = $1",
    )
    .bind(id)
    .bind(parent.to_string())
    .execute(pool())
    .await
    .expect("set a parent by SQL");
}

/// Whether link `id` is among its own ancestors, as stored.
async fn in_a_loop(id: Uuid) -> bool {
    let mut seen = vec![id];
    let mut at = id;
    while let Some(parent) = parent_of(at).await {
        if parent == id {
            return true;
        }
        if seen.contains(&parent) {
            return false;
        }
        seen.push(parent);
        at = parent;
    }
    false
}

/// The refusals of field values `result` carries, as `(field, code, message)`.
fn refusals<T: std::fmt::Debug>(result: &anyhow::Result<T>) -> Vec<(String, String, String)> {
    let e = result.as_ref().expect_err("refused");
    let Some(invalid) = e.downcast_ref::<InvalidFieldValues>() else {
        panic!("not a refusal of a field value: {e:#}");
    };
    invalid
        .0
        .iter()
        .map(|e| (e.field.clone(), e.code.to_string(), e.message.clone()))
        .collect()
}

/// The one code `result` was refused with, on the parent field.
fn parent_code<T: std::fmt::Debug>(result: &anyhow::Result<T>) -> String {
    let refused = refusals(result);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].0, "parent", "{refused:?}");
    refused[0].1.clone()
}

// =============================================================================
// Crossed moves
// =============================================================================

/// The two moves `moves` (each a link and the parent it is moved under),
/// through `ItemService`, at once, each held once it has read its parent: how
/// many are applied, and whether a link of `links` is then its own ancestor.
/// Each refusal is a loop's. With `locked` false the menu lock is off, and the
/// two are also held once both have checked and before either commits.
async fn crossed(
    site: &Arc<Site>,
    moves: [(Uuid, Uuid); 2],
    links: &[Uuid],
    locked: bool,
) -> (usize, bool) {
    let held = Arc::new(Barrier::new(2));
    let checked = Arc::new(Barrier::new(2));
    let tasks = moves.map(|(id, parent)| {
        let (site, held, checked) = (Arc::clone(site), Arc::clone(&held), Arc::clone(&checked));
        tokio::spawn(async move {
            let change = site.move_edit(id, Some(parent)).await;
            let items = Arc::clone(host_app().state.items());
            items.invalidate(id);
            let user = site.user();
            let save = test_hooks::hold_after_first_check(held, items.update(id, change, &user));
            if locked {
                site.own.within(save).await
            } else {
                site.own
                    .within(test_hooks::without_menu_lock(checked, save))
                    .await
            }
        })
    });
    let mut applied = 0;
    for task in tasks {
        let result = task.await.expect("the move ends");
        match &result {
            Ok(Some(_)) => applied += 1,
            Ok(None) => panic!("the link to move is not found"),
            Err(_) => assert_eq!(parent_code(&result), "cycle"),
        }
    }
    // As many of the moves are stored as were applied.
    let mut stored = 0;
    for (id, parent) in moves {
        stored += usize::from(parent_of(id).await == Some(parent));
    }
    assert_eq!(stored, applied, "each applied move is stored, and no other");
    let mut looped = false;
    for link in links {
        looped |= in_a_loop(*link).await;
    }
    (applied, looped)
}

/// Four links in two branches, A over B and C over D, and two moves that each
/// close a loop with the other: A under D while C is moved under B. Neither
/// move locks a row the other writes, so only the menu lock stands between
/// them.
async fn four_crossed(site: &Arc<Site>, menu: &str, locked: bool) -> (usize, bool) {
    let a = site.link(menu, "A", None).await;
    let b = site.link(menu, "B", Some(a)).await;
    let c = site.link(menu, "C", None).await;
    let d = site.link(menu, "D", Some(c)).await;
    crossed(site, [(a, d), (c, b)], &[a, b, c, d], locked).await
}

/// A moved under B while B is moved under A leaves one applied and the other
/// refused, every time; so do two moves of four links that together close a
/// loop.
#[test]
fn crossed_moves_leave_one_applied_and_one_refused() {
    run_test(async {
        let site = site("bg15t-cross").await;
        site.menu("side", 9).await;
        for round in 0..10 {
            let a = site.link("side", "A", None).await;
            let b = site.link("side", "B", None).await;
            let (applied, looped) = crossed(&site, [(a, b), (b, a)], &[a, b], true).await;
            assert_eq!(applied, 1, "round {round}: exactly one move is applied");
            assert!(!looped, "round {round}: no link is its own ancestor");

            let (applied, looped) = four_crossed(&site, "side", true).await;
            assert_eq!(
                applied, 1,
                "round {round}: exactly one of the four's moves is applied"
            );
            assert!(
                !looped,
                "round {round}: no link of the four is its own ancestor"
            );
        }
    });
}

/// The four links' moves with the lock switched off store the loop, so the
/// test above is the lock's. (A under B while B is moved under A, unlocked,
/// is not a loop either way: each write's reference to the other's row waits
/// for that row, and the database ends one of the two as a deadlock.)
#[test]
fn crossed_moves_without_the_lock_store_a_loop() {
    run_test(async {
        let site = site("bg15t-unlocked").await;
        site.menu("side", 9).await;
        let (applied, looped) = four_crossed(&site, "side", false).await;
        assert_eq!(applied, 2, "both moves are applied");
        assert!(looped, "and the links are in a loop");
    });
}

// =============================================================================
// Deletes
// =============================================================================

/// A link deleted while a link under it is edited, the edit held once it has
/// read the link it is under: neither waits for the other for ever, and the
/// child is left under a link that is there, its parent's parent.
#[test]
fn a_link_deleted_while_its_child_is_edited_leaves_the_child_placed() {
    run_test(async {
        let site = site("bg15t-delete").await;
        site.menu("side", 9).await;
        for round in 0..50 {
            let top = site.link("side", "Top", None).await;
            let middle = site.link("side", "Middle", Some(top)).await;
            let child = site.link("side", "Child", Some(middle)).await;
            let mut fields = stored_fields(child).await;
            fields["weight"] = json!(round);
            let change = edit(fields);

            let barrier = Arc::new(Barrier::new(2));
            let editing = {
                let (site, barrier) = (Arc::clone(&site), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let items = Arc::clone(host_app().state.items());
                    items.invalidate(child);
                    let user = site.user();
                    let save = test_hooks::hold_after_first_check(
                        barrier,
                        items.update(child, change, &user),
                    );
                    site.own.within(save).await
                })
            };
            let deleting = {
                let (site, barrier) = (Arc::clone(&site), Arc::clone(&barrier));
                tokio::spawn(async move {
                    barrier.wait().await;
                    site.delete(middle).await
                })
            };
            let deleted = deleting.await.expect("the delete ends");
            assert!(deleted.expect("the delete is applied"), "round {round}");
            let edited = editing.await.expect("the edit ends");
            if edited.is_err() {
                // The edit came second and named the deleted link.
                let refused = refusals(&edited);
                assert_eq!(refused[0].0, "parent", "round {round}: {refused:?}");
            }
            assert_eq!(
                parent_of(child).await,
                Some(top),
                "round {round}: the child is under the deleted link's parent"
            );
        }
    });
}

// =============================================================================
// Two menus
// =============================================================================

/// Two writes that each touch the same two menus, named in opposite orders,
/// lock them in one order and so never wait for each other for ever: a move
/// of a link between two menus is such a write.
#[test]
fn opposite_moves_between_two_menus_never_deadlock() {
    use trovato_kernel::content::menu_tree::lock_menus;

    run_test(async {
        let site = site("bg15t-two").await;
        site.menu("left", 9).await;
        site.menu("right", 9).await;
        let barrier = Arc::new(Barrier::new(2));
        let writers = [["left", "right"], ["right", "left"]].map(|menus| {
            let (site, barrier) = (Arc::clone(&site), Arc::clone(&barrier));
            tokio::spawn(async move {
                for _ in 0..20 {
                    barrier.wait().await;
                    let mut tx = pool().begin().await.expect("begin");
                    site.own
                        .within(lock_menus(&mut tx, &menus))
                        .await
                        .expect("lock both menus");
                    tx.commit().await.expect("commit");
                }
            })
        });
        for writer in writers {
            writer.await.expect("the writer ends");
        }
        let unknown = {
            let mut tx = pool().begin().await.expect("begin");
            site.own
                .within(lock_menus(&mut tx, &["left", "nowhere"]))
                .await
        };
        let refused = refusals(&unknown);
        assert_eq!(refused[0].0, "parent", "{refused:?}");
    });
}

// =============================================================================
// Depth
// =============================================================================

/// A link moved with the links under it is as deep as the deepest of them: a
/// branch three links high is refused where its last would be deeper than the
/// menu allows, and taken one level higher.
#[test]
fn a_moved_branch_is_as_deep_as_its_deepest_link() {
    run_test(async {
        let site = site("bg15t-depth").await;
        site.menu("side", 4).await;
        let first = site.link("side", "First", None).await;
        let second = site.link("side", "Second", Some(first)).await;
        let branch = site.link("side", "Branch", None).await;
        let under = site.link("side", "Under", Some(branch)).await;
        let last = site.link("side", "Last", Some(under)).await;

        let refused = site.move_to(branch, Some(second)).await;
        assert_eq!(parent_code(&refused), "max_depth");
        assert_eq!(
            parent_of(branch).await,
            None,
            "the branch stays where it was"
        );

        site.move_to(branch, Some(first))
            .await
            .expect("one level higher fits");
        assert_eq!(parent_of(branch).await, Some(first));

        // Its last link is at the menu's depth now: nothing goes under it.
        let deeper = site.try_link("side", "Deeper", Some(last)).await;
        assert_eq!(parent_code(&deeper), "max_depth");
        site.try_link("side", "Beside", Some(under))
            .await
            .expect("a link beside the last one fits");
    });
}

// =============================================================================
// Count
// =============================================================================

/// A menu holds 10,000 links: the next is refused, and of two that race for
/// the last place one is made.
#[test]
fn the_ten_thousand_and_first_link_is_refused() {
    run_test(async {
        let site = site("bg15t-count").await;
        site.menu("full", 9).await;
        site.fill("full", MAX_LINKS).await;
        let refused = site.try_link("full", "One more", None).await;
        assert_eq!(parent_code(&refused), "cardinality");
        assert_eq!(site.count("full").await, MAX_LINKS);

        site.menu("nearly", 9).await;
        site.fill("nearly", MAX_LINKS - 1).await;
        let barrier = Arc::new(Barrier::new(2));
        let creates = ["Left", "Right"].map(|title| {
            let (site, barrier) = (Arc::clone(&site), Arc::clone(&barrier));
            tokio::spawn(async move {
                let new = NewMenuLink::new("nearly", title, json!({ "uri": "/x" }));
                let user = site.user();
                let items = Arc::clone(host_app().state.items());
                let make =
                    test_hooks::hold_after_first_check(barrier, items.create_menu_link(new, &user));
                site.own.within(make).await
            })
        });
        let mut made = 0;
        for task in creates {
            let result = task.await.expect("the create ends");
            match &result {
                Ok(_) => made += 1,
                Err(_) => assert_eq!(parent_code(&result), "cardinality"),
            }
        }
        assert_eq!(made, 1, "one link takes the last place");
        assert_eq!(site.count("nearly").await, MAX_LINKS);
    });
}

// =============================================================================
// Repairs
// =============================================================================

/// A menu that holds a loop, or links deeper than it allows, written past the
/// checks by SQL, is not stuck: a write that makes neither worse is taken, and
/// the loop can be cut.
#[test]
fn a_menu_holding_a_loop_can_be_repaired() {
    run_test(async {
        let site = site("bg15t-repair").await;
        site.menu("side", 3).await;
        let a = site.link("side", "A", None).await;
        let b = site.link("side", "B", Some(a)).await;
        let root = site.link("side", "Root", None).await;
        force_parent(a, b).await;
        assert!(in_a_loop(a).await);

        // An edit of a link in the loop that leaves its parent alone.
        let mut fields = stored_fields(a).await;
        fields["weight"] = json!(5);
        site.update(a, edit(fields))
            .await
            .expect("an edit in the loop");
        // A link moved beside the loop.
        let other = site.link("side", "Other", None).await;
        site.move_to(other, Some(root))
            .await
            .expect("a move beside the loop");
        // The loop cut: B under the root, A still under B.
        site.move_to(b, Some(root)).await.expect("cut the loop");
        assert!(!in_a_loop(a).await && !in_a_loop(b).await);
        assert_eq!(parent_of(a).await, Some(b));

        // Too deep by SQL: a chain of five in a menu of three.
        let chain = [
            site.link("side", "One", None).await,
            site.link("side", "Two", None).await,
            site.link("side", "Three", None).await,
            site.link("side", "Four", None).await,
            site.link("side", "Five", None).await,
        ];
        for pair in chain.windows(2) {
            force_parent(pair[1], pair[0]).await;
        }
        // An edit deep in it that leaves its parent alone.
        let mut fields = stored_fields(chain[4]).await;
        fields["weight"] = json!(2);
        site.update(chain[4], edit(fields))
            .await
            .expect("an edit of a link already too deep");
        // A move that makes it less deep, if not yet deep enough.
        site.move_to(chain[3], Some(chain[1]))
            .await
            .expect("a move that lifts a branch");
        // A move that makes it deeper is refused.
        let deeper = site.move_to(other, Some(chain[3])).await;
        assert_eq!(parent_code(&deeper), "max_depth");
    });
}

// =============================================================================
// Every path
// =============================================================================

/// A WAT probe that calls `save-item` with `payload`.
fn save_item_probe(payload: &str) -> String {
    let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
    let len = payload.len();
    format!(
        r#"
(module
  (import "trovato:kernel/item-api" "save-item"
    (func $call (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (data (i32.const 0) "{escaped}")
  (func (export "run") (result i32)
    (call $call (i32.const 0) (i32.const {len}) (i32.const 8192) (i32.const 16384))))
"#
    )
}

/// What a plugin's `save-item` of `payload` returns, as `user` on `site`.
async fn plugin_save(site: &Site, user: UserContext, payload: &Value) -> i32 {
    use trovato_kernel::plugin::limits::ResourceLimits;
    use trovato_kernel::plugin::{DbPolicy, PluginState};
    use trovato_kernel::tap::{RequestServices, RequestState};
    use wasmtime::{Engine, Linker, Module, Store};

    let engine = Engine::new(&wasmtime::Config::new()).expect("an engine");
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    trovato_kernel::host::register_all(&mut linker).expect("register host functions");
    let module =
        Module::new(&engine, save_item_probe(&payload.to_string())).expect("compile the probe");
    let services =
        RequestServices::for_background(pool().clone(), None, None, reqwest::Client::new());
    services.set_item_service(host_app().state.items());
    let state = PluginState::with_db_policy(
        RequestState::new(user, services),
        "menu_probe".to_string(),
        Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    site.own
        .within(async {
            let instance = linker
                .instantiate_async(&mut store, &module)
                .await
                .expect("the probe instantiates");
            let run = instance
                .get_typed_func::<(), i32>(&mut store, "run")
                .expect("the probe exports run");
            run.call_async(&mut store, ())
                .await
                .expect("the probe runs")
        })
        .await
}

/// Each refusal reads the same whatever writes it: the same field, code and
/// words from a create and from an edit, and a plugin's `save-item` is told
/// its fields were refused and changes nothing.
///
/// The form, the JSON API, MCP and both imports find no menu link item yet, so
/// they write none (`menu_link_items_test`); the refusals are made in
/// `apply_row_effects`, which they share with these.
#[test]
fn every_refusal_reads_the_same_on_every_path() {
    run_test(async {
        let site = site("bg15t-paths").await;
        site.menu("side", 2).await;
        let top = site.link("side", "Top", None).await;
        let under = site.link("side", "Under", Some(top)).await;
        let other = site.link("side", "Other", None).await;

        // A loop, from an edit and from a plugin.
        let looped = site.move_to(top, Some(under)).await;
        let cycle = refusals(&looped);
        assert_eq!(cycle.len(), 1, "{cycle:?}");
        assert_eq!(
            (cycle[0].0.as_str(), cycle[0].1.as_str()),
            ("parent", "cycle")
        );
        // A link named as its own parent reads as any loop.
        let own = site.move_to(top, Some(top)).await;
        assert_eq!(refusals(&own), cycle, "its own parent is a loop");
        let mut fields = stored_fields(top).await;
        fields["parent"] = json!(under);
        let code = plugin_save(&site, site.user(), &json!({ "id": top, "fields": fields })).await;
        assert_eq!(code, trovato_sdk::host_errors::ERR_ITEM_INVALID_FIELDS);
        assert_eq!(
            parent_of(top).await,
            None,
            "the plugin's loop is not stored"
        );

        // Too deep, from a create, an edit and a plugin.
        let made = site.try_link("side", "Deep", Some(under)).await;
        let moved = site.move_to(other, Some(under)).await;
        let depth = refusals(&made);
        assert_eq!(depth, refusals(&moved), "a create and an edit read alike");
        assert_eq!(
            (depth[0].0.as_str(), depth[0].1.as_str()),
            ("parent", "max_depth")
        );
        let mut fields = stored_fields(other).await;
        fields["parent"] = json!(under);
        let code = plugin_save(
            &site,
            site.user(),
            &json!({ "id": other, "fields": fields }),
        )
        .await;
        assert_eq!(code, trovato_sdk::host_errors::ERR_ITEM_INVALID_FIELDS);
        assert_eq!(
            parent_of(other).await,
            None,
            "the plugin's move is not stored"
        );
    });
}

// =============================================================================
// Writers that come late to the lock
// =============================================================================

/// `trovato import` locks a link's menu before the link it deletes, as every
/// writer of links does: while another write holds the menu, the import waits
/// for it holding no lock on the link, so that write can still take what it
/// needs of the link (a key share, as a new link under it takes) and finish.
#[test]
fn an_import_locks_the_menu_before_the_link_it_deletes() {
    run_test(async {
        let site = site("bg15t-import-delete").await;
        site.menu("side", 9).await;
        let link = site.link("side", "Gone", None).await;

        // A write to the menu's links is under way.
        let mut other = pool().begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM menu WHERE tenant_id = $1 AND name = 'side' \
             FOR NO KEY UPDATE",
        )
        .bind(site.own.tenant)
        .fetch_one(&mut *other)
        .await
        .unwrap();
        let line = format!(
            "{}\n",
            json!({ "type": "delete", "kind": "item", "id": link })
        );
        let importing = {
            let site = Arc::clone(&site);
            tokio::spawn(async move {
                site.own
                    .within(trovato_kernel::import::import(
                        &host_app().state,
                        line.as_bytes(),
                        false,
                    ))
                    .await
            })
        };
        assert!(
            waits_for(holder, &importing).await,
            "the import ended without waiting for the menu"
        );
        let writing = async {
            let free = sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR KEY SHARE NOWAIT")
                .bind(link)
                .execute(&mut *other)
                .await;
            let _ = other.rollback().await;
            free.map(|_| ())
        };
        let (report, free) = tokio::join!(importing, writing);
        let report = report.expect("the import ends");
        free.expect("the import has not locked the link before its menu");
        assert_eq!(report.expect("imports").of("item").deleted, 1);
        assert_eq!(site.count("side").await, 0, "the link is deleted");
    });
}

/// A write of a link through a path that does not lock the menu first (the
/// model's own `Item::update`) is checked under the lock all the same.
#[test]
fn a_link_written_past_item_service_is_still_checked() {
    run_test(async {
        let site = site("bg15t-unlocked").await;
        site.menu("side", 9).await;
        let top = site.link("side", "Top", None).await;
        let under = site.link("side", "Under", Some(top)).await;
        let change = site.move_edit(top, Some(under)).await;
        let looped = site
            .own
            .within(Item::update(pool(), top, site.owner, change))
            .await;
        assert_eq!(parent_code(&looped), "cycle");
        assert_eq!(parent_of(top).await, None, "the loop is not stored");
    });
}

/// Deleting a link of a two link loop stored past the checks moves the other
/// to the top: never under itself.
#[test]
fn deleting_a_link_of_a_loop_leaves_no_link_its_own_parent() {
    run_test(async {
        let site = site("bg15t-loop-delete").await;
        site.menu("side", 9).await;
        let a = site.link("side", "A", None).await;
        let b = site.link("side", "B", Some(a)).await;
        force_parent(a, b).await;
        assert!(in_a_loop(b).await);
        assert!(site.delete(a).await.expect("the delete is applied"));
        assert_eq!(parent_of(b).await, None, "B is at the top");
        // The tree is whole again: B takes a link under it.
        site.link("side", "Under B", Some(b)).await;
    });
}

/// Whether a backend comes to wait for the backend `holder` before `task`
/// ends: polled, never slept on.
async fn waits_for<T>(holder: i32, task: &tokio::task::JoinHandle<T>) -> bool {
    loop {
        let done = task.is_finished();
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(pool())
        .await
        .unwrap();
        if waiting {
            return true;
        }
        if done {
            return false;
        }
        tokio::task::yield_now().await;
    }
}

/// A transaction holding the lock on `menu` of `site`, and its backend.
async fn hold_menu(site: &Site, menu: &str) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = pool().begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM menu WHERE tenant_id = $1 AND name = $2 FOR NO KEY UPDATE",
    )
    .bind(site.own.tenant)
    .bind(menu)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    (tx, holder)
}

/// An edit of a link through the model's own `Item::update`, which does not
/// lock the menu first, while another write holds the menu and then needs the
/// link's row (as a delete of its parent does): the edit lets go of the row
/// and waits for the menu, so neither ends in a deadlock.
#[test]
fn an_edit_past_item_service_waits_for_the_menu_holding_no_row() {
    run_test(async {
        let site = site("bg15t-model-wait").await;
        site.menu("side", 9).await;
        let top = site.link("side", "Top", None).await;
        let child = site.link("side", "Child", Some(top)).await;
        let mut fields = stored_fields(child).await;
        fields["weight"] = json!(7);
        let change = edit(fields);

        let (mut other, holder) = hold_menu(&site, "side").await;
        let editing = {
            let site = Arc::clone(&site);
            tokio::spawn(async move {
                site.own
                    .within(Item::update(pool(), child, site.owner, change))
                    .await
            })
        };
        assert!(
            waits_for(holder, &editing).await,
            "the edit ended without waiting for the menu"
        );
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(child)
            .execute(&mut *other)
            .await
            .expect("the menu's holder takes the link's row: the edit holds none");
        other.commit().await.expect("the holder commits");
        let edited = editing.await.expect("the edit ends");
        assert!(edited.expect("the edit is applied").is_some());
        assert_eq!(stored_fields(child).await["weight"], json!(7));
        assert_eq!(parent_of(child).await, Some(top));
    });
}

/// An unscoped `trovato import` that names another site's link refuses it
/// without waiting for that site's menu.
#[test]
fn an_import_leaves_another_sites_menu_alone() {
    run_test(async {
        let site = site("bg15t-import-foreign").await;
        site.menu("side", 9).await;
        let link = site.link("side", "Theirs", None).await;
        let (other, holder) = hold_menu(&site, "side").await;
        let line = format!(
            "{}\n",
            json!({ "type": "delete", "kind": "item", "id": link })
        );
        let importing = tokio::spawn(async move {
            trovato_kernel::import::import(&host_app().state, line.as_bytes(), false).await
        });
        assert!(
            !waits_for(holder, &importing).await,
            "the import waited for another site's menu"
        );
        let _ = other.rollback().await;
        let refused = importing.await.expect("the import ends");
        assert!(refused.is_err(), "another site's link is refused");
        assert_eq!(site.count("side").await, 1, "the link is still there");
    });
}

// =============================================================================
// Parents written another way
// =============================================================================

/// A parent is a link's id as a link is written: hyphenated and lower case.
/// One written any other way names no link and is refused, so the checks,
/// which read the stored rows by SQL, never miss a parent.
#[test]
fn a_parent_written_another_way_is_refused() {
    run_test(async {
        let site = site("bg15t-parent-form").await;
        site.menu("side", 9).await;
        let a = site.link("side", "A", None).await;
        let b = site.link("side", "B", None).await;
        for other in [
            json!(a.simple().to_string()),
            json!(a.to_string().to_uppercase()),
            json!({ "target_id": a }),
        ] {
            let mut fields = stored_fields(b).await;
            fields["parent"] = other.clone();
            let refused = site.update(b, edit(fields)).await;
            assert_eq!(parent_code(&refused), "shape", "{other}");
            assert_eq!(parent_of(b).await, None, "{other}: B stays at the top");
        }
        // Written the one way, the loop it would have hidden is refused.
        site.move_to(b, Some(a)).await.expect("B under A");
        assert_eq!(parent_code(&site.move_to(a, Some(b)).await), "cycle");
    });
}

// =============================================================================
// Repairs that would make it worse
// =============================================================================

/// In a menu already too deep, a link moved from one too deep branch to a
/// deeper one is refused, and taken where it is as deep or less.
#[test]
fn a_move_deeper_in_a_menu_already_too_deep_is_refused() {
    run_test(async {
        let site = site("bg15t-overdeep").await;
        site.menu("side", 3).await;
        let chain = |names: &'static [&'static str]| {
            let site = Arc::clone(&site);
            async move {
                let mut ids = Vec::new();
                for name in names {
                    ids.push(site.link("side", name, None).await);
                }
                for pair in ids.windows(2) {
                    force_parent(pair[1], pair[0]).await;
                }
                ids
            }
        };
        // P5 at depth 5, Q4 at depth 4, and the leaf under Q4 at depth 5.
        let p = chain(&["P1", "P2", "P3", "P4", "P5"]).await;
        let q = chain(&["Q1", "Q2", "Q3", "Q4", "Leaf"]).await;
        let leaf = q[4];
        let deeper = site.move_to(leaf, Some(p[4])).await;
        assert_eq!(parent_code(&deeper), "max_depth");
        assert_eq!(parent_of(leaf).await, Some(q[3]), "the leaf stays");
        site.move_to(leaf, Some(p[3]))
            .await
            .expect("as deep as it was");
        site.move_to(leaf, Some(q[2])).await.expect("less deep");
        assert_eq!(parent_of(leaf).await, Some(q[2]));
    });
}

/// A loop stored past the checks takes in no link that was not in it: a move
/// that would is refused, one that makes the loop smaller is taken, and the
/// loop can be cut.
#[test]
fn a_loop_takes_in_no_other_link() {
    run_test(async {
        let site = site("bg15t-loop-grow").await;
        site.menu("side", 9).await;
        // A under B and B under A, with C under B.
        let a = site.link("side", "A", None).await;
        let b = site.link("side", "B", Some(a)).await;
        let c = site.link("side", "C", Some(b)).await;
        force_parent(a, b).await;
        for (id, parent) in [(a, c), (b, c)] {
            let grown = site.move_to(id, Some(parent)).await;
            assert_eq!(parent_code(&grown), "cycle");
        }
        assert_eq!(parent_of(a).await, Some(b));
        assert_eq!(parent_of(b).await, Some(a));
        assert!(!in_a_loop(c).await, "C is in no loop");

        // A loop of three, A under B under C under A, made smaller: A under C.
        force_parent(c, a).await;
        force_parent(b, c).await;
        assert!(in_a_loop(a).await && in_a_loop(b).await && in_a_loop(c).await);
        site.move_to(a, Some(c))
            .await
            .expect("a smaller loop of links that were in it");
        assert!(!in_a_loop(b).await, "B is out of the loop");
        site.move_to(a, None).await.expect("cut the loop");
        assert!(!in_a_loop(a).await && !in_a_loop(c).await);
    });
}

/// Deleting a link stored as its own parent moves the links under it to the
/// top, in their fields and their new revision.
#[test]
fn deleting_a_link_its_own_parent_moves_its_children_to_the_top() {
    run_test(async {
        let site = site("bg15t-self-delete").await;
        site.menu("side", 9).await;
        let a = site.link("side", "A", None).await;
        let b = site.link("side", "B", Some(a)).await;
        force_parent(a, a).await;
        assert!(site.delete(a).await.expect("the delete is applied"));
        assert_eq!(parent_of(b).await, None, "B is at the top");
        let revision: Option<Value> = sqlx::query_scalar(
            "SELECT r.fields -> 'parent' FROM item i \
             JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
        )
        .bind(b)
        .fetch_one(pool())
        .await
        .unwrap();
        assert_eq!(revision, None, "B's revision has no parent");
        site.link("side", "Under B", Some(b)).await;
    });
}

// =============================================================================
// Menu records
// =============================================================================

/// A menu's `max_depth` is not lowered below its links: a config import of
/// the record is refused while a link is deeper, and changes nothing.
#[test]
fn a_menu_is_not_made_shallower_than_its_links() {
    run_test(async {
        let site = site("bg15t-shallower").await;
        site.menu("side", 9).await;
        let a = site.link("side", "A", None).await;
        let b = site.link("side", "B", Some(a)).await;
        site.link("side", "C", Some(b)).await;
        let save = |depth: i32| {
            let site = Arc::clone(&site);
            async move {
                let mut menu = Menu::named("side", "side");
                menu.max_depth = depth;
                site.own.within(menu.save(pool())).await
            }
        };
        save(2).await.expect_err("a link is at depth 3");
        let depth: i32 =
            sqlx::query_scalar("SELECT max_depth FROM menu WHERE tenant_id = $1 AND name = 'side'")
                .bind(site.own.tenant)
                .fetch_one(pool())
                .await
                .unwrap();
        assert_eq!(depth, 9, "the record is unchanged");
        save(3).await.expect("as deep as the links");
        save(12).await.expect("deeper");
    });
}

// =============================================================================
// Generated links
// =============================================================================

/// `trovato generate --menu-links` writes no link its menu cannot take: none
/// deeper than the menu allows, and none past 10,000.
#[test]
fn generated_links_fit_their_menu() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg15t_gen").await;
        let pool = db.pool();
        let dir = common::project_root().join("crates/kernel/migrations");
        sqlx::migrate::Migrator::new(dir.as_path())
            .await
            .expect("the migrations")
            .run(pool)
            .await
            .expect("migrate");
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, \
             plugin, settings) \
             VALUES ('blog', 'Blog', '', true, 'Title', 'core', '{\"fields\": []}')",
        )
        .execute(pool)
        .await
        .expect("the blog type");
        let default_site = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        sqlx::query(
            "INSERT INTO menu (tenant_id, name, label, max_depth) VALUES ($1, 'main', 'Main', 1) \
             ON CONFLICT (tenant_id, name) DO UPDATE SET max_depth = 1",
        )
        .bind(default_site)
        .execute(pool)
        .await
        .expect("a menu one level deep");
        let links = |pool: &PgPool| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE kind = 7")
                    .fetch_one(&pool)
                    .await
                    .expect("count")
            }
        };
        let options = |menu_links| trovato_kernel::generate::GenerateOptions {
            items: 5,
            comments: 0,
            tags: 2,
            users: 2,
            media: 0,
            menu_links,
            tiles: 0,
            seed: 5,
            batch: 7,
            parallel: 2,
        };
        let generate = |menu_links| {
            let pool = pool.clone();
            async move {
                trovato_kernel::generate::generate(
                    &pool,
                    &options(menu_links),
                    "bg15t-password-0",
                    |_| {},
                )
                .await
            }
        };
        generate(20).await.expect_err("two levels in a menu of one");
        assert_eq!(links(pool).await, 0, "no link is written");

        // A menu of 9,990 links takes no 20 more.
        sqlx::query("UPDATE menu SET max_depth = 9 WHERE tenant_id = $1 AND name = 'main'")
            .bind(default_site)
            .execute(pool)
            .await
            .unwrap();
        // The anonymous user, whom the migrations make.
        let author = Uuid::nil();
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                               fields, tenant_id, menu_name) \
             SELECT gen_random_uuid(), 'menu_link', 'Link ' || n, 1, $1, 0, 0, $2, \
                    jsonb_build_object('link', jsonb_build_object('uri', '/x')), $3, 'main' \
             FROM generate_series(1, $4) n",
        )
        .bind(author)
        .bind(LIVE_STAGE_ID)
        .bind(default_site)
        .bind(MAX_LINKS - 10)
        .execute(pool)
        .await
        .expect("fill the menu");
        generate(20).await.expect_err("more than a menu holds");
        assert_eq!(links(pool).await, MAX_LINKS - 10, "no link is written");
    });
}
