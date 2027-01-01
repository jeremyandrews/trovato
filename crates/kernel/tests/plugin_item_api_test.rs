#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `item-api` host functions, driven through the real kernel linker.
//!
//! These four functions decided nothing before: they read and wrote through the
//! `Item` model and used the requesting user only as an author id. A plugin
//! handling an anonymous visitor's request could read an unpublished item and
//! its restricted fields, list them, and rewrite or delete any item on the
//! site. `host/item.rs` had one test and it checked that the functions
//! registered, so none of that was visible.
//!
//! Each test here drives a WAT module against `host::register_all` — the same
//! linker production uses — over a live pool, with a request state carrying the
//! user under test. What is asserted is the host function's answer and, for the
//! writes, whether the row actually changed.
//!
//! ## Prerequisites
//!
//! `DATABASE_URL`, migrated, and the field-access reference plugin built:
//! `cargo build -p trovato_field_access_ref --target wasm32-wasip1 --release
//!  && cp target/wasm32-wasip1/release/trovato_field_access_ref.wasm
//!     plugins/trovato_field_access_ref/`

mod common;

use std::sync::Arc;

use serde_json::json;
use sqlx::PgPool;
use trovato_kernel::host;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginState};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_sdk::host_errors;
use uuid::Uuid;
use wasmtime::{Engine, Linker, Module, Store};

// =============================================================================
// Harness
// =============================================================================

/// A WAT probe that calls one `item-api` function with a JSON argument.
///
/// All four take a pointer/length pair and three of them take an output buffer
/// too, so one generator covers them with the output pair made optional.
fn item_probe(func: &str, payload: &str, with_out: bool) -> String {
    let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
    let len = payload.len();
    let (params, args) = if with_out {
        (
            "i32 i32 i32 i32",
            "\n        (i32.const 8192) (i32.const 16384)",
        )
    } else {
        ("i32 i32", "")
    };
    format!(
        r#"
(module
  (import "trovato:kernel/item-api" "{func}"
    (func $call (param {params}) (result i32)))
  (memory (export "memory") 8)
  (data (i32.const 0) "{escaped}")
  (func (export "run") (result i32)
    (call $call (i32.const 0) (i32.const {len}){args})))
"#
    )
}

/// What a probe returned: the host code, and the JSON it wrote when positive.
struct Answer {
    code: i32,
    body: String,
}

impl Answer {
    fn denied_or_missing(&self) -> bool {
        self.code >= 0 && self.body == "null"
    }
}

async fn probe_pool() -> PgPool {
    // Building a plugin client needs it, whichever test runs first.
    trovato_kernel::tls::install_crypto_provider();
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string());
    let pool = PgPool::connect(&url).await.expect("connect test DB");
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run migrations");
    pool
}

/// Build the plugin state a probe runs in: the user under test, services with
/// the item service wired (so the access decision has something to decide
/// with), and the plugin's declared background capability.
fn probe_state(
    pool: &PgPool,
    user: UserContext,
    item_background: bool,
    items: &Arc<trovato_kernel::content::ItemService>,
) -> PluginState {
    let services =
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new());
    services.set_item_service(items);
    let request = RequestState::new(user, services);
    PluginState::with_db_policy(
        request,
        "item_probe".to_string(),
        Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    )
    .with_item_background(item_background)
}

/// Run one probe and read back what it wrote.
async fn run(
    pool: &PgPool,
    user: UserContext,
    items: &Arc<trovato_kernel::content::ItemService>,
    func: &str,
    payload: &str,
    with_out: bool,
    item_background: bool,
) -> Answer {
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");

    let wat = item_probe(func, payload, with_out);
    let module = Module::new(&engine, &wat).expect("compile item-api probe WAT");
    let mut store = Store::new(&engine, probe_state(pool, user, item_background, items));
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("module instantiates against the kernel linker");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .expect("module exports run");
    let code = run.call_async(&mut store, ()).await.expect("run completes");

    let body = if with_out && code > 0 {
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        let mut buf = vec![0u8; code as usize];
        memory.read(&store, 8192, &mut buf).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    } else {
        String::new()
    };
    Answer { code, body }
}

fn items_for(pool: &PgPool) -> Arc<trovato_kernel::content::ItemService> {
    Arc::new(common::item_service_with_ref_plugin(pool.clone()))
}

/// Seed one item and return its id. `status` 0 is unpublished, 1 published.
async fn seed_item(
    pool: &PgPool,
    item_type: &str,
    author: Uuid,
    status: i16,
    fields: serde_json::Value,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, fields) \
         VALUES ($1, $2, $3, $4, $5, 1, 1, $6, $7)",
    )
    .bind(id)
    .bind(item_type)
    .bind(format!("probe {id}"))
    .bind(status)
    .bind(author)
    .bind(LIVE_STAGE_ID)
    .bind(fields)
    .execute(pool)
    .await
    .expect("seed item");
    id
}

async fn ensure_type(pool: &PgPool, machine: &str) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, 'item-api probe fixture', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(machine)
    .execute(pool)
    .await
    .expect("seed item type");
}

/// A real, rightless user row.
///
/// `item.author_id` is a foreign key, so a `UserContext` carrying an invented
/// uuid cannot write even when the gate lets it through — which would make a
/// "the row is unchanged" assertion pass for the wrong reason, and hide a
/// regression that reopened the write. These users are real, so the only thing
/// standing between them and the row is the decision under test.
async fn rightless_user(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, 'x', $3, 1)")
        .bind(id)
        .bind(format!("itemprobe-{}", id.simple()))
        .bind(format!("itemprobe-{}@example.invalid", id.simple()))
        .execute(pool)
        .await
        .expect("seed a rightless user");
    id
}

async fn some_user(pool: &PgPool) -> Uuid {
    sqlx::query_scalar("SELECT id FROM users LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("a user exists after migrations")
}

async fn status_of(pool: &PgPool, id: Uuid) -> Option<i16> {
    sqlx::query_scalar("SELECT status FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("read status")
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

// =============================================================================
// Reads
// =============================================================================

/// An anonymous visitor's plugin could read an unpublished item by id.
#[tokio::test]
async fn anonymous_get_item_cannot_read_an_unpublished_item() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 0, json!({})).await;
    let items = items_for(&pool);

    let answer = run(
        &pool,
        UserContext::anonymous(),
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(
        answer.denied_or_missing(),
        "an unpublished item must read as missing to an anonymous caller, got: {} / {}",
        answer.code,
        answer.body
    );

    // The same call as an administrator returns it, so the test is about the
    // decision and not about the item being unreachable.
    let seen = run(
        &pool,
        admin(),
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(
        seen.body.contains(&id.to_string()),
        "an administrator must still read it: {} / {}",
        seen.code,
        seen.body
    );

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

/// And could list it.
#[tokio::test]
async fn anonymous_query_items_omits_an_unpublished_item() {
    let pool = probe_pool().await;
    // A type of its own: the listing is newest first and cut at 100, so among the
    // pages every earlier run left on the database the probe item is not on it.
    let ty = format!("pia_{}", &Uuid::now_v7().simple().to_string()[20..]);
    ensure_type(&pool, &ty).await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, &ty, author, 0, json!({})).await;
    let items = items_for(&pool);

    let query = json!({"type": ty, "status": 0, "limit": 100}).to_string();
    let answer = run(
        &pool,
        UserContext::anonymous(),
        &items,
        "query-items",
        &query,
        true,
        false,
    )
    .await;
    assert!(answer.code >= 0, "the query itself must succeed");
    assert!(
        !answer.body.contains(&id.to_string()),
        "an unpublished item must not appear in an anonymous listing: {}",
        answer.body
    );

    let seen = run(&pool, admin(), &items, "query-items", &query, true, false).await;
    assert!(
        seen.body.contains(&id.to_string()),
        "an administrator must still see it in the listing"
    );

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM item_type WHERE type = $1")
        .bind(&ty)
        .execute(&pool)
        .await
        .ok();
}

/// The field tier, not just the item tier. `trovato_field_access_ref` denies
/// `ssn` on a `person` item to a viewer without `view pii`, so a caller who may
/// see the item must still not see that field through `get-item`.
#[tokio::test]
async fn get_item_drops_a_field_the_user_may_not_view() {
    let pool = probe_pool().await;
    ensure_type(&pool, "person").await;
    let author = some_user(&pool).await;
    let id = seed_item(
        &pool,
        "person",
        author,
        1,
        json!({"ssn": "123-45-6789", "nickname": "visible"}),
    )
    .await;
    let items = items_for(&pool);

    // `access content` is what makes a published item viewable; the point of
    // this test is the field tier, so the item tier has to be satisfied first.
    let without_pii =
        UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
    let answer = run(
        &pool,
        without_pii,
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(answer.code >= 0, "a published item is readable");
    assert!(
        !answer.body.contains("123-45-6789"),
        "ssn must be dropped for a viewer without `view pii`: {}",
        answer.body
    );
    assert!(
        answer.body.contains("visible"),
        "the ungoverned field must survive: {}",
        answer.body
    );

    let with_pii = UserContext::authenticated(
        Uuid::now_v7(),
        vec!["access content".to_string(), "view pii".to_string()],
    );
    let permitted = run(
        &pool,
        with_pii,
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(
        permitted.body.contains("123-45-6789"),
        "a viewer holding `view pii` must still see it: {}",
        permitted.body
    );

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

// =============================================================================
// Writes
// =============================================================================

/// A plugin could rewrite any item by id on behalf of a user with no rights to it.
#[tokio::test]
async fn a_user_without_edit_rights_cannot_update_another_users_item() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let items = items_for(&pool);

    let stranger = UserContext::authenticated(rightless_user(&pool).await, vec![]);
    let payload = json!({"id": id.to_string(), "title": "rewritten by a stranger"}).to_string();
    let answer = run(&pool, stranger, &items, "save-item", &payload, true, false).await;
    assert_eq!(
        answer.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "an update without edit access must be refused"
    );

    let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(
        title, "rewritten by a stranger",
        "the row must be unchanged"
    );

    // An administrator still writes it.
    let allowed = run(&pool, admin(), &items, "save-item", &payload, true, false).await;
    assert!(allowed.code >= 0, "an administrator must still update it");

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

/// And delete it.
#[tokio::test]
async fn a_user_without_delete_rights_cannot_delete_another_users_item() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let items = items_for(&pool);

    let stranger = UserContext::authenticated(rightless_user(&pool).await, vec![]);
    let answer = run(
        &pool,
        stranger,
        &items,
        "delete-item",
        &id.to_string(),
        false,
        false,
    )
    .await;
    assert_eq!(
        answer.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "a delete without delete access must be refused"
    );
    assert!(
        status_of(&pool, id).await.is_some(),
        "the item must still be there"
    );

    let allowed = run(
        &pool,
        admin(),
        &items,
        "delete-item",
        &id.to_string(),
        false,
        false,
    )
    .await;
    assert_eq!(allowed.code, 0, "an administrator must still delete it");
    assert!(
        status_of(&pool, id).await.is_none(),
        "and the row must be gone"
    );
}

/// A translation is an item in the store and none to a plugin: its id is a
/// miss at every door for items, for an administrator too, whose words stay.
#[tokio::test]
async fn a_translation_is_no_item_to_a_plugin() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let cleanup = pool.clone();
    common::defer_cleanup(move || async move {
        common::remove_translations(&cleanup, id).await;
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&cleanup)
            .await
            .ok();
    });
    // The app's start adds it, and no app has started yet when this test runs
    // first on a fresh database.
    sqlx::query("INSERT INTO language (id, label) VALUES ('it', 'Italian') ON CONFLICT DO NOTHING")
        .execute(&pool)
        .await
        .expect("the language of the translation");
    let words = common::translate(&pool, id, "it", "Pagina tradotta", json!({})).await;
    let items = items_for(&pool);

    let read = run(
        &pool,
        admin(),
        &items,
        "get-item",
        &words.to_string(),
        true,
        false,
    )
    .await;
    assert!(read.denied_or_missing(), "{} / {}", read.code, read.body);
    let save = json!({"id": words, "type": "page", "title": "Rubato", "fields": {}}).to_string();
    let saved = run(&pool, admin(), &items, "save-item", &save, true, false).await;
    assert!(saved.denied_or_missing(), "{} / {}", saved.code, saved.body);
    let id_text = words.to_string();
    let deleted = run(
        &pool,
        admin(),
        &items,
        "delete-item",
        &id_text,
        false,
        false,
    )
    .await;
    assert_eq!(deleted.code, host_errors::ERR_ITEM_NOT_FOUND);
    let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1 AND kind = 8")
        .bind(words)
        .fetch_one(&pool)
        .await
        .expect("the translation is still there");
    assert_eq!(title, "Pagina tradotta");

    // The original answers, so the misses are about the translation.
    let seen = run(
        &pool,
        admin(),
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(seen.body.contains(&id.to_string()), "{}", seen.code);
}

/// A create needs the permission the item routes check for the same act.
#[tokio::test]
async fn a_user_without_the_create_permission_cannot_create() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let items = items_for(&pool);

    let stranger = UserContext::authenticated(rightless_user(&pool).await, vec![]);
    let payload = json!({"type": "page", "title": "made by a stranger"}).to_string();
    let answer = run(&pool, stranger, &items, "save-item", &payload, true, false).await;
    assert_eq!(
        answer.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "a create without `create page content` must be refused"
    );

    let holder = UserContext::authenticated(
        some_user(&pool).await,
        vec!["create page content".to_string()],
    );
    let allowed = run(&pool, holder, &items, "save-item", &payload, true, false).await;
    assert!(
        allowed.code >= 0,
        "a user holding the permission must still create: {} / {}",
        allowed.code,
        allowed.body
    );

    sqlx::query("DELETE FROM item WHERE title = 'made by a stranger'")
        .execute(&pool)
        .await
        .ok();
}

// =============================================================================
// Background contexts
// =============================================================================

/// A background call has no user to act as, so it needs the capability.
#[tokio::test]
async fn a_background_call_without_the_capability_is_refused() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let items = items_for(&pool);

    for (func, payload, with_out) in [
        ("get-item", id.to_string(), true),
        ("query-items", json!({"type": "page"}).to_string(), true),
        (
            "save-item",
            json!({"id": id.to_string(), "title": "from cron"}).to_string(),
            true,
        ),
        ("delete-item", id.to_string(), false),
    ] {
        let answer = run(
            &pool,
            common::system_context(&pool).await,
            &items,
            func,
            &payload,
            with_out,
            false,
        )
        .await;
        assert_eq!(
            answer.code,
            host_errors::ERR_ITEM_BACKGROUND_DENIED,
            "{func} from a background context without the capability must be refused"
        );
    }
    assert!(
        status_of(&pool, id).await.is_some(),
        "and nothing must have been written or deleted"
    );

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

/// With the capability, a background call behaves as every call did before.
#[tokio::test]
async fn a_background_call_with_the_capability_acts_with_kernel_authority() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 0, json!({})).await;
    let items = items_for(&pool);

    let answer = run(
        &pool,
        common::system_context(&pool).await,
        &items,
        "get-item",
        &id.to_string(),
        true,
        true,
    )
    .await;
    assert!(
        answer.body.contains(&id.to_string()),
        "a declared background caller must read even an unpublished item: {} / {}",
        answer.code,
        answer.body
    );

    let saved = run(
        &pool,
        common::system_context(&pool).await,
        &items,
        "save-item",
        &json!({"id": id.to_string(), "status": 1}).to_string(),
        true,
        true,
    )
    .await;
    assert!(saved.code >= 0, "and must still write");
    assert_eq!(status_of(&pool, id).await, Some(1), "the write landed");

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

// =============================================================================
// Re-entrancy
// =============================================================================

/// The access decision dispatches `tap_item_access`, and a plugin handling that
/// tap can call `get-item`, which asks for another decision. Without a guard
/// that is unbounded recursion; with one it is a denial.
///
/// Driven directly rather than through a fixture plugin: what has to hold is
/// that an item-api call *made inside a decision* is refused, and the marker
/// the host functions read is the thing under test.
#[tokio::test]
async fn an_item_api_call_inside_an_access_decision_fails_closed() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let items = items_for(&pool);
    let pool2 = pool.clone();
    let items2 = Arc::clone(&items);
    let id2 = id;

    // Outside a decision, an administrator reads the item.
    let outside = run(
        &pool,
        admin(),
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(
        outside.body.contains(&id.to_string()),
        "the control: the same call succeeds outside a decision"
    );

    // Inside one, the same call is refused without dispatching anything.
    let inside = trovato_kernel::content::reentry::deciding_access_for_test(async move {
        run(
            &pool2,
            admin(),
            &items2,
            "get-item",
            &id2.to_string(),
            true,
            false,
        )
        .await
    })
    .await;
    assert_eq!(
        inside.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "an item-api call inside an access decision must fail closed"
    );

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

// =============================================================================
// Production wiring
// =============================================================================

/// The one piece the probes above cannot cover: that a real `AppState` actually
/// binds the item service into the services every request-scoped dispatch
/// clones.
///
/// Every other test here wires the handle itself, so all of them would still
/// pass if `AppState` never called `set_item_service`. What would happen in
/// production then is that each request-scoped item-api call reports
/// `ERR_NO_SERVICES` — a fail-closed break rather than a silent hole, but a
/// break, and one no other test would catch.
///
/// The handle is also weak, so this asserts it upgrades while the app is alive:
/// a cycle-free wiring that drops its target immediately would be just as
/// broken as no wiring at all.
#[test]
fn the_app_binds_an_item_service_into_its_tap_services() {
    common::run_test(async {
        let app = common::shared_app().await;
        assert!(
            app.state.tap_services().item_service().is_some(),
            "AppState must bind the item service the item-api host functions decide with"
        );
    });
}

/// Services with no item service bound refuse with their own code, not with
/// `ERR_NO_SERVICES`, which is what `tap_cron` and `tap_queue_worker` answered
/// for every write while their services lacked the binding (U40).
#[tokio::test]
async fn an_unbound_item_service_is_its_own_refusal() {
    let pool = probe_pool().await;
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let payload = json!({ "type": "page", "title": "unbound" }).to_string();
    let module = Module::new(&engine, item_probe("save-item", &payload, true))
        .expect("compile item-api probe WAT");
    let services =
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new());
    let state = PluginState::with_db_policy(
        RequestState::new(common::system_context(&pool).await, services),
        "item_probe".to_string(),
        Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    )
    .with_item_background(true);
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("module instantiates against the kernel linker");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .expect("module exports run");
    let code = run.call_async(&mut store, ()).await.expect("run completes");
    assert_eq!(code, host_errors::ERR_ITEM_SERVICE_UNAVAILABLE);
}

// =============================================================================
// Writes go through `ItemService` (B68 Part 2)
//
// `save-item` and `delete-item` wrote through the `Item` model, so a plugin's
// write fired none of the item write taps, ran neither write gate, and left the
// item cache serving the old row. These drive a write through the probe and
// watch for it from a second plugin, `test_item_writer`, which logs every item
// write tap it receives to `tiw_log`.
// =============================================================================

/// Serializes creating `tiw_log` across tests, binaries and shards.
const TIW_LOG_LOCK: i64 = 0x0B68_0000_0002;

/// The witness plugin's log table. The fixture writes it with `execute-raw`;
/// the suite creates it, so no plugin migration has to run.
async fn ensure_tiw_log(pool: &PgPool) {
    let mut tx = pool.begin().await.expect("begin tiw_log setup");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TIW_LOG_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take tiw_log lock");
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS tiw_log (\
           id BIGSERIAL PRIMARY KEY, tap TEXT NOT NULL, item_id TEXT NOT NULL, \
           title TEXT NOT NULL, note TEXT NOT NULL)",
    )
    .execute(&mut *tx)
    .await
    .expect("create tiw_log");
    tx.commit().await.expect("commit tiw_log setup");
}

/// The witness's log for one title, in the order the taps fired.
async fn taps_titled(pool: &PgPool, title: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT tap FROM tiw_log WHERE title = $1 ORDER BY id")
        .bind(title)
        .fetch_all(pool)
        .await
        .expect("read tiw_log")
}

/// The witness's log for one item id, in order, as `tap` or `tap:note`.
async fn taps_for(pool: &PgPool, id: Uuid) -> Vec<String> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT tap, note FROM tiw_log WHERE item_id = $1 ORDER BY id")
            .bind(id.to_string())
            .fetch_all(pool)
            .await
            .expect("read tiw_log");
    rows.into_iter()
        .map(|(tap, note)| {
            if note.is_empty() {
                tap
            } else {
                format!("{tap}:{note}")
            }
        })
        .collect()
}

async fn forget(pool: &PgPool, id: Uuid, title_prefix: &str) {
    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM tiw_log WHERE item_id = $1 OR title LIKE $2")
        .bind(id.to_string())
        .bind(format!("{title_prefix}%"))
        .execute(pool)
        .await
        .ok();
}

/// An item service whose dispatcher has `test_item_writer` loaded, with the
/// services wired so the witness's own item-api calls reach the same service.
struct Witnessed {
    items: Arc<trovato_kernel::content::ItemService>,
    dispatcher: Arc<trovato_kernel::tap::TapDispatcher>,
    services: RequestServices,
}

fn witnessed(pool: &PgPool) -> Witnessed {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};

    let name = "test_item_writer";
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins").join(name))
        .unwrap_or_else(|e| {
            panic!(
                "failed to load fixture '{name}': {e:#}\n\
                 build it first: cargo build -p {name} --target wasm32-wasip1 --release \
                 && cp target/wasm32-wasip1/release/{name}.wasm plugins/{name}/"
            )
        });
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));
    let items = Arc::new(trovato_kernel::content::ItemService::new(
        pool.clone(),
        Arc::clone(&dispatcher),
        services.clone(),
        std::time::Duration::from_secs(60),
        Default::default(),
    ));
    services.set_item_service(&items);
    Witnessed {
        items,
        dispatcher,
        services,
    }
}

fn unique(prefix: &str) -> String {
    format!("{prefix} {}", Uuid::now_v7().simple())
}

/// A plugin's create fires presave, insert and the index tap on another plugin.
#[tokio::test]
async fn save_item_create_fires_the_write_taps_on_another_plugin() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let w = witnessed(&pool);
    let title = unique("b68 create");

    let payload = json!({"type": "page", "title": title}).to_string();
    let answer = run(&pool, admin(), &w.items, "save-item", &payload, true, false).await;
    assert!(answer.code >= 0, "the create must succeed: {}", answer.code);
    let id: Uuid = serde_json::from_str::<serde_json::Value>(&answer.body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    assert_eq!(
        taps_titled(&pool, &title).await,
        vec!["presave", "insert", "update_index"],
        "a plugin's create must fire the same taps a person's does"
    );
    forget(&pool, id, &title).await;
}

/// A plugin's update fires presave, update and the index tap.
#[tokio::test]
async fn save_item_update_fires_the_write_taps_on_another_plugin() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let w = witnessed(&pool);
    let title = unique("b68 update");

    let payload = json!({"id": id.to_string(), "title": title}).to_string();
    let answer = run(&pool, admin(), &w.items, "save-item", &payload, true, false).await;
    assert!(answer.code >= 0, "the update must succeed: {}", answer.code);
    assert_eq!(
        taps_titled(&pool, &title).await,
        vec!["presave", "update", "update_index"],
        "a plugin's update must fire the same taps a person's does"
    );
    forget(&pool, id, &title).await;
}

/// A plugin's delete fires `tap_item_delete`.
#[tokio::test]
async fn delete_item_fires_the_delete_tap_on_another_plugin() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let w = witnessed(&pool);

    let answer = run(
        &pool,
        admin(),
        &w.items,
        "delete-item",
        &id.to_string(),
        false,
        false,
    )
    .await;
    assert_eq!(answer.code, 0, "the delete must succeed");
    assert_eq!(taps_for(&pool, id).await, vec!["delete"]);
    assert!(status_of(&pool, id).await.is_none(), "and the row is gone");
    forget(&pool, id, "-").await;
}

/// Deleting an id that names no item is a miss, not a success (BL-25).
#[tokio::test]
async fn delete_item_on_a_missing_id_reports_a_miss() {
    let pool = probe_pool().await;
    let items = items_for(&pool);
    let answer = run(
        &pool,
        admin(),
        &items,
        "delete-item",
        &Uuid::now_v7().to_string(),
        false,
        false,
    )
    .await;
    assert!(
        answer.code < 0,
        "deleting nothing must not report success, got {}",
        answer.code
    );
}

/// A user who may edit but not publish cannot publish through a plugin: the
/// service's publish gate decides, as it does for the edit form.
#[tokio::test]
async fn save_item_runs_the_publish_gate() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 0, json!({})).await;
    let items = items_for(&pool);

    let editor = UserContext::authenticated(
        rightless_user(&pool).await,
        vec!["edit any content".to_string(), "access content".to_string()],
    );
    let payload = json!({"id": id.to_string(), "status": 1}).to_string();
    let answer = run(&pool, editor, &items, "save-item", &payload, true, false).await;
    assert_eq!(
        answer.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "publishing without `publish content` must be refused"
    );
    assert_eq!(
        status_of(&pool, id).await,
        Some(0),
        "the item stays unpublished"
    );
    forget(&pool, id, "-").await;
}

/// A user who may edit the item but not a governed field cannot write that
/// field through a plugin: the service's field gate decides.
#[tokio::test]
async fn save_item_runs_the_field_gate() {
    let pool = probe_pool().await;
    ensure_type(&pool, "person").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "person", author, 1, json!({"ssn": "111"})).await;
    let items = items_for(&pool);

    let editor = UserContext::authenticated(
        rightless_user(&pool).await,
        vec!["edit any content".to_string(), "access content".to_string()],
    );
    let payload = json!({"id": id.to_string(), "fields": {"ssn": "999"}}).to_string();
    let answer = run(&pool, editor, &items, "save-item", &payload, true, false).await;
    assert_eq!(
        answer.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "writing a field the user may not edit must be refused"
    );
    let ssn: Option<String> = sqlx::query_scalar("SELECT fields->>'ssn' FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ssn.as_deref(), Some("111"), "the field is unchanged");
    forget(&pool, id, "-").await;
}

/// The defect as Ritrovo measured it: after a plugin updates an item, the item
/// route kept serving the old title for up to `CACHE_TTL_ITEMS`.
#[test]
fn after_a_plugin_update_the_item_route_serves_the_new_title() {
    common::run_test(async {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};

        let app = common::shared_app().await;
        ensure_type(&app.db, "page").await;
        let author = some_user(&app.db).await;
        let id = seed_item(&app.db, "page", author, 1, json!({})).await;
        let get = || async {
            let response = app
                .request(
                    Request::get(format!("/api/v1/item/{id}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["title"]
                .as_str()
                .unwrap()
                .to_string()
        };

        // Warm the cache with the old title.
        assert_eq!(get().await, format!("probe {id}"));

        let title = unique("b68 cache");
        let payload = json!({"id": id.to_string(), "title": title}).to_string();
        let answer = run(
            &app.db,
            admin(),
            app.state.items(),
            "save-item",
            &payload,
            true,
            false,
        )
        .await;
        assert!(answer.code >= 0, "the plugin update must succeed");
        assert_eq!(
            get().await,
            title,
            "the item route must serve the plugin's write at once, not after CACHE_TTL_ITEMS"
        );
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// A tap that rewrites the item it was told about terminates: the nested write
/// does not fire its taps back into the plugin making it.
#[tokio::test]
async fn a_tap_that_rewrites_the_same_item_terminates() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let w = witnessed(&pool);
    let title = unique("echo");

    let payload = json!({"id": id.to_string(), "title": title}).to_string();
    let answer = run(&pool, admin(), &w.items, "save-item", &payload, true, false).await;
    assert!(answer.code >= 0, "the outer write must succeed");

    assert_eq!(
        taps_for(&pool, id).await,
        vec!["update", "echo:saved", "update_index"],
        "the echo writes once and its own taps are not fired back into it"
    );
    let stored: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        stored,
        format!("{title}+"),
        "exactly one nested write landed"
    );
    forget(&pool, id, &title).await;
}

/// A background write from a plugin holding `item_background` goes through the
/// service too, so the taps fire.
#[tokio::test]
async fn a_background_write_with_the_capability_fires_the_taps() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 0, json!({})).await;
    let w = witnessed(&pool);
    let title = unique("b68 background");

    let payload = json!({"id": id.to_string(), "title": title, "status": 1}).to_string();
    let answer = run(
        &pool,
        common::system_context(&pool).await,
        &w.items,
        "save-item",
        &payload,
        true,
        true,
    )
    .await;
    assert!(answer.code >= 0, "a declared background write succeeds");
    assert_eq!(status_of(&pool, id).await, Some(1));
    assert_eq!(
        taps_titled(&pool, &title).await,
        vec!["presave", "update", "update_index"]
    );
    forget(&pool, id, &title).await;
}

/// `language` on create is stored when the site has it and refused otherwise.
#[tokio::test]
async fn save_item_create_takes_a_known_language_and_refuses_an_unknown_one() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let items = items_for(&pool);
    let title = unique("b68 language");

    let known = json!({"type": "page", "title": title, "language": "en"}).to_string();
    let answer = run(&pool, admin(), &items, "save-item", &known, true, false).await;
    assert!(answer.code >= 0, "a known language is accepted");
    let body: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
    assert_eq!(body["language"], "en");
    let id: Uuid = body["id"].as_str().unwrap().parse().unwrap();

    let unknown = json!({"type": "page", "title": title, "language": "xx-none"}).to_string();
    let refused = run(&pool, admin(), &items, "save-item", &unknown, true, false).await;
    assert_eq!(
        refused.code,
        host_errors::ERR_PARAM_DESERIALIZE,
        "a language the site does not have is refused"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE title = $1")
        .bind(&title)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "and nothing was created for it");
    forget(&pool, id, &title).await;
}

/// The item-api bindings a plugin calls, end to end: create, read, list,
/// update, delete, and a second delete that is a miss.
#[tokio::test]
async fn the_item_api_bindings_round_trip_from_a_plugin() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let w = witnessed(&pool);
    let title = unique("b68 roundtrip");

    let state = RequestState::new(admin(), w.services.clone());
    let result = w
        .dispatcher
        .dispatch_to_plugin(
            "tap_queue_worker",
            &json!({"type": "page", "title": title}).to_string(),
            "test_item_writer",
            state,
        )
        .await
        .expect("the fixture's round trip ran");
    let out: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    let id: Uuid = out["id"].as_str().expect("created").parse().unwrap();

    assert_eq!(out["created_title"], title.as_str());
    assert_eq!(out["get"], title.as_str());
    assert_eq!(out["query_found"], true);
    assert_eq!(out["update"], format!("{title} (edited)"));
    assert_eq!(out["delete"], 0);
    assert!(
        out["delete_again"].as_i64().unwrap() < 0,
        "a second delete is a miss: {out}"
    );
    assert_eq!(out["get_after_delete"], serde_json::Value::Null);
    forget(&pool, id, &title).await;
}

/// The depth bound, driven directly: a write made inside
/// `MAX_ITEM_WRITE_DEPTH` plugins' write taps is refused before anything is
/// written. Reaching that depth through real plugins would take that many
/// fixtures each writing from a tap; the stack is the thing under test.
#[tokio::test]
async fn a_write_nested_past_the_depth_bound_is_refused() {
    use trovato_kernel::content::reentry::{MAX_ITEM_WRITE_DEPTH, handling_writes_for_test};

    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let items = items_for(&pool);
    let title = unique("b68 depth");
    let payload = json!({"id": id.to_string(), "title": title}).to_string();

    let around: Vec<String> = (0..MAX_ITEM_WRITE_DEPTH)
        .map(|n| format!("plugin_{n}"))
        .collect();
    let (pool2, items2, payload2) = (pool.clone(), Arc::clone(&items), payload.clone());
    let refused = handling_writes_for_test(around, async move {
        run(
            &pool2,
            admin(),
            &items2,
            "save-item",
            &payload2,
            true,
            false,
        )
        .await
    })
    .await;
    assert_eq!(refused.code, host_errors::ERR_ITEM_WRITE_DEPTH);
    let stored: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(stored, title, "nothing was written");

    // One level shallower is still allowed.
    let shallower: Vec<String> = (1..MAX_ITEM_WRITE_DEPTH)
        .map(|n| format!("plugin_{n}"))
        .collect();
    let (pool3, items3) = (pool.clone(), Arc::clone(&items));
    let allowed = handling_writes_for_test(shallower, async move {
        run(&pool3, admin(), &items3, "save-item", &payload, true, false).await
    })
    .await;
    assert!(allowed.code >= 0, "a write inside fewer taps succeeds");
    forget(&pool, id, &title).await;
}

// =============================================================================
// B87b: a plugin's write and a revert carry the same side effects
// =============================================================================

/// A plugin's `save-item` create gets the alias its type's pathauto pattern
/// asks for: pathauto runs in `ItemService`, not in the edit form's handler.
#[tokio::test]
async fn save_item_create_gets_its_pathauto_alias() {
    let pool = probe_pool().await;
    let item_type = "b87b_plugin_alias";
    ensure_type(&pool, item_type).await;
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'pathauto_patterns', $2) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = site_config.value || EXCLUDED.value",
    )
    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
    .bind(json!({ item_type: "plugin-made/[title]" }))
    .execute(&pool)
    .await
    .expect("set the pattern");
    let items = items_for(&pool);
    let title = unique("b87b plugin");

    let payload = json!({"type": item_type, "title": title}).to_string();
    let answer = run(&pool, admin(), &items, "save-item", &payload, true, false).await;
    assert!(answer.code >= 0, "the create must succeed: {}", answer.code);
    let id: Uuid = serde_json::from_str::<serde_json::Value>(&answer.body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let aliases: Vec<String> = sqlx::query_scalar("SELECT alias FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .fetch_all(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .execute(&pool)
        .await
        .ok();
    forget(&pool, id, &title).await;
    assert_eq!(
        aliases,
        vec![format!(
            "/plugin-made/{}",
            trovato_kernel::services::pathauto::slugify(&title)
        )],
        "a plugin's create must get the same alias a person's does"
    );
}

/// A revert is an update: it fires the presave tap and reindexes, as an edit
/// does, where it used to write the row and fire `tap_item_update` alone.
#[tokio::test]
async fn a_revert_fires_presave_and_reindexes() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let w = witnessed(&pool);
    let first = unique("b87b revert from");
    let second = unique("b87b revert to");

    let created = w
        .items
        .create(
            trovato_kernel::models::CreateItem {
                item_type: "page".to_string(),
                title: first.clone(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(json!({})),
                stage_id: None,
                language: None,
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create");
    let original_revision = created.current_revision_id.expect("a first revision");
    w.items
        .update(
            created.id,
            trovato_kernel::models::UpdateItem {
                author_id: None,
                created: None,
                stage_id: None,
                title: Some(second.clone()),
                status: None,
                promote: None,
                sticky: None,
                fields: None,
                log: None,
            },
            &admin(),
        )
        .await
        .expect("update")
        .expect("the item");
    sqlx::query("DELETE FROM tiw_log WHERE title = $1 OR item_id = $2")
        .bind(&first)
        .bind(created.id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let reverted = w
        .items
        .revert_to_revision(created.id, original_revision, &admin())
        .await
        .expect("revert");
    assert_eq!(reverted.title, first);

    let taps = taps_titled(&pool, &first).await;
    // The titles are this run's own: a shared prefix would delete the other copy's log.
    forget(&pool, created.id, &first).await;
    forget(&pool, created.id, &second).await;
    assert_eq!(
        taps,
        vec!["presave", "update", "update_index"],
        "a revert must fire the taps an edit does"
    );
}

/// A save decided again because another one landed first asks the presave taps
/// again only when what they are given has changed: a plugin's presave may pay
/// for a service.
#[tokio::test]
async fn a_save_decided_again_runs_an_unchanged_presave_once() {
    use trovato_kernel::models::{CreateItem, UpdateItem};
    let pool = probe_pool().await;
    let machine = format!(
        "b403_presave_{}",
        &Uuid::now_v7().simple().to_string()[20..]
    );
    ensure_type(&pool, &machine).await;
    sqlx::query("UPDATE item_type SET settings = '{\"moderation\": true}' WHERE type = $1")
        .bind(&machine)
        .execute(&pool)
        .await
        .unwrap();
    ensure_tiw_log(&pool).await;
    let w = witnessed(&pool);
    let [first, other, last] = ["first", "other", "last"].map(|t| unique(&format!("b403 {t}")));
    let input = CreateItem {
        item_type: machine.clone(),
        title: first.clone(),
        author_id: Uuid::nil(),
        status: None,
        promote: None,
        sticky: None,
        fields: Some(json!({})),
        stage_id: None,
        language: None,
        log: None,
    };
    let item = w.items.create(input, &admin()).await.expect("create");
    let save = |title: &str| {
        let input = UpdateItem {
            author_id: None,
            created: None,
            stage_id: None,
            title: Some(title.to_string()),
            status: None,
            promote: None,
            sticky: None,
            fields: Some(json!({})),
            log: None,
        };
        let items = Arc::clone(&w.items);
        async move {
            let by = admin();
            items
                .update_moderated(item.id, input, Some("draft"), &by)
                .await
        }
    };
    let saved = trovato_kernel::content::item_checks::test_hooks::overtaken(save(&last), async {
        save(&other).await.expect("the other save");
    })
    .await;
    let taps = taps_titled(&pool, &last).await;
    for title in [&first, &other, &last] {
        forget(&pool, item.id, title).await;
    }
    sqlx::query("DELETE FROM item_type WHERE type = $1")
        .bind(&machine)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(saved.expect("saved").expect("the item").title, last);
    assert_eq!(taps, vec!["presave", "update", "update_index"]);
}

// =============================================================================
// Field values (B72)
// =============================================================================

/// `save-item` runs the same field value check as every other write path:
/// more values than a field's cardinality allows, or a value that is not a tag
/// of a `CategoryReference` field's category, is refused with
/// `ERR_ITEM_INVALID_FIELDS` (-65) and writes nothing; values within the
/// limits save as the array they were given.
#[tokio::test]
async fn save_item_runs_the_field_value_check() {
    // `host_errors::ERR_ITEM_INVALID_FIELDS`.
    const ERR_ITEM_INVALID_FIELDS: i32 = -65;
    const TYPE: &str = "b72_plugin_tags";
    let pool = probe_pool().await;

    sqlx::query(
        "INSERT INTO category (id, label, description, hierarchy, weight) \
         VALUES ('b72_plugin_topics', 'Plugin topics', NULL, 0, 0) ON CONFLICT (tenant_id, id) DO NOTHING",
    )
    .execute(&pool)
    .await
    .unwrap();
    let topics: Vec<Uuid> = (1..=4)
        .map(|n| {
            format!("0193b72b-0000-7000-8000-00000000000{n}")
                .parse()
                .unwrap()
        })
        .collect();
    for (n, id) in topics.iter().enumerate() {
        // A tag item (BG11 part 13); seeded once for every test of the file.
        let label = format!("Plugin topic {n}");
        let mut tag = common::tags::SeedTag::new(*id, "b72_plugin_topics", &label);
        tag.created = 1;
        common::tags::insert_tag(&pool, tag).await;
    }
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, 'save-item field value fixture', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
    )
    .bind(TYPE)
    .bind(json!({ "fields": [
        { "field_name": "field_topics", "field_type": { "CategoryReference": "b72_plugin_topics" },
          "label": "Topics", "cardinality": 3 },
        { "field_name": "field_lead", "field_type": { "CategoryReference": "b72_plugin_topics" },
          "label": "Lead" }
    ]}))
    .execute(&pool)
    .await
    .unwrap();
    let items = items_for(&pool);

    let marker = Uuid::now_v7().simple().to_string();
    let save = |title: String, fields: serde_json::Value| {
        json!({ "type": TYPE, "title": title, "status": 1, "fields": fields }).to_string()
    };
    let count = |title: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item WHERE title = $1")
                .bind(title)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    let refused = [
        ("four topics", json!({ "field_topics": topics })),
        ("two leads", json!({ "field_lead": [topics[0], topics[1]] })),
        ("not a tag", json!({ "field_topics": [Uuid::now_v7()] })),
    ];
    for (case, fields) in refused {
        let title = format!("b72 plugin {case} {marker}");
        let answer = run(
            &pool,
            admin(),
            &items,
            "save-item",
            &save(title.clone(), fields),
            true,
            false,
        )
        .await;
        assert_eq!(
            answer.code, ERR_ITEM_INVALID_FIELDS,
            "{case}: {}",
            answer.body
        );
        assert_eq!(count(title).await, 0, "{case}: nothing is written");
    }

    let title = format!("b72 plugin saved {marker}");
    let answer = run(
        &pool,
        admin(),
        &items,
        "save-item",
        &save(title.clone(), json!({ "field_topics": &topics[..3] })),
        true,
        false,
    )
    .await;
    assert!(answer.code > 0, "three topics save: {}", answer.code);
    let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE title = $1")
        .bind(&title)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(fields["field_topics"], json!(&topics[..3]));
    sqlx::query("DELETE FROM item WHERE type = $1")
        .bind(TYPE)
        .execute(&pool)
        .await
        .ok();
}

// =============================================================================
// Comment override (B239)
// =============================================================================

/// A plugin reads an item's own comment override through `get-item` and sets
/// it through `save-item`, through `ItemService::set_comment_mode`: gated by
/// `set item comment status` the same way every other item write is gated,
/// and a refused write changes nothing.
#[tokio::test]
async fn save_item_sets_the_items_comment_override_through_the_host_call() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let author = some_user(&pool).await;
    let id = seed_item(&pool, "page", author, 1, json!({})).await;
    let items = items_for(&pool);

    // A fresh item has no override: `get-item` reads `comment_mode` as null.
    let seen = run(
        &pool,
        admin(),
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(
        seen.body.contains("\"comment_mode\":null"),
        "a fresh item has no override: {}",
        seen.body
    );

    // Without `set item comment status` the write is refused, and the column
    // stays untouched.
    let stranger = UserContext::authenticated(
        rightless_user(&pool).await,
        vec!["edit any content".to_string(), "access content".to_string()],
    );
    let refused = run(
        &pool,
        stranger,
        &items,
        "save-item",
        &json!({"id": id.to_string(), "comment_mode": "hidden"}).to_string(),
        true,
        false,
    )
    .await;
    assert_eq!(
        refused.code,
        host_errors::ERR_ITEM_ACCESS_DENIED,
        "setting the comment override needs `set item comment status`"
    );
    let untouched: Option<String> =
        sqlx::query_scalar("SELECT comment_mode FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(untouched, None, "the refused write changed nothing");

    // A holder of the permission sets it, and `get-item` reads it back.
    let holder = UserContext::authenticated(
        rightless_user(&pool).await,
        vec![
            "edit any content".to_string(),
            "access content".to_string(),
            "set item comment status".to_string(),
        ],
    );
    let answer = run(
        &pool,
        holder,
        &items,
        "save-item",
        &json!({"id": id.to_string(), "comment_mode": "hidden"}).to_string(),
        true,
        false,
    )
    .await;
    assert!(answer.code > 0, "the write must succeed: {}", answer.code);
    let stored: Option<String> = sqlx::query_scalar("SELECT comment_mode FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored.as_deref(), Some("hidden"));

    let seen_again = run(
        &pool,
        admin(),
        &items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(
        seen_again.body.contains("\"comment_mode\":\"hidden\""),
        "get-item must read the override back: {}",
        seen_again.body
    );

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

// =============================================================================
// A save that names the revision it was decided on (BG11p9)
// =============================================================================

/// The item as `get-item` hands it to a plugin.
async fn got(
    pool: &PgPool,
    items: &Arc<trovato_kernel::content::ItemService>,
    id: Uuid,
) -> serde_json::Value {
    let answer = run(
        pool,
        admin(),
        items,
        "get-item",
        &id.to_string(),
        true,
        false,
    )
    .await;
    assert!(answer.code > 0, "read the item: {}", answer.code);
    serde_json::from_str(&answer.body).expect("the item's JSON")
}

/// `expected_revision_id` writes while the item is still at that revision, and
/// refuses with nothing written once anybody has saved it since. A guard that
/// cannot be read is refused, never dropped.
#[tokio::test]
async fn save_item_with_an_expected_revision_writes_only_over_that_revision() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let items = items_for(&pool);
    let made_as = unique("guard");
    let created = json!({"type": "page", "title": made_as, "status": 0}).to_string();
    let created = run(&pool, admin(), &items, "save-item", &created, true, false).await;
    let created: serde_json::Value = serde_json::from_str(&created.body).unwrap();
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let judged = got(&pool, &items, id).await["current_revision_id"].clone();
    assert!(judged.is_string(), "get-item names the revision");

    let save = |body: serde_json::Value| {
        let (pool, items) = (pool.clone(), Arc::clone(&items));
        async move {
            run(
                &pool,
                admin(),
                &items,
                "save-item",
                &body.to_string(),
                true,
                false,
            )
            .await
            .code
        }
    };
    for unreadable in [json!(null), json!(7), json!("not an id"), json!("")] {
        assert_eq!(
            save(json!({"id": id, "status": 1, "expected_revision_id": unreadable})).await,
            host_errors::ERR_PARAM_DESERIALIZE
        );
    }
    assert_eq!(
        save(json!({"type": "page", "title": "x", "expected_revision_id": judged})).await,
        host_errors::ERR_PARAM_DESERIALIZE,
        "a create was decided on no revision"
    );
    assert_eq!(status_of(&pool, id).await, Some(0), "nothing was written");

    assert!(save(json!({"id": id, "title": "edited"})).await > 0);
    assert_eq!(
        save(json!({"id": id, "status": 1, "expected_revision_id": judged})).await,
        host_errors::ERR_ITEM_CHANGED
    );
    assert_eq!(status_of(&pool, id).await, Some(0), "nothing was written");

    let now = got(&pool, &items, id).await["current_revision_id"].clone();
    assert!(save(json!({"id": id, "status": 1, "expected_revision_id": now})).await > 0);
    assert_eq!(status_of(&pool, id).await, Some(1));

    let missing = json!({"id": Uuid::now_v7(), "status": 1, "expected_revision_id": now});
    let missing = run(
        &pool,
        admin(),
        &items,
        "save-item",
        &missing.to_string(),
        true,
        false,
    )
    .await;
    assert_eq!(missing.body, "null", "no such item, as without the guard");
    forget(&pool, id, &made_as).await;
}

/// `address` gives an item its web address, on a create and on an update, and
/// replaces the one it had. A kernel path, another page's address and what is no
/// path are refused with nothing written.
#[tokio::test]
async fn save_item_gives_an_item_its_address_or_writes_nothing() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let items = items_for(&pool);
    let title = unique("address");
    let path = title.replace(' ', "-");
    let save = |body: serde_json::Value| {
        let (pool, items) = (pool.clone(), Arc::clone(&items));
        async move {
            run(
                &pool,
                admin(),
                &items,
                "save-item",
                &body.to_string(),
                true,
                false,
            )
            .await
        }
    };
    let addresses = |id: Uuid| {
        let pool = pool.clone();
        async move {
            trovato_kernel::models::UrlAlias::find_by_source(&pool, &format!("/item/{id}"))
                .await
                .unwrap()
                .into_iter()
                .map(|a| a.alias)
                .collect::<Vec<_>>()
        }
    };

    let made = save(json!({"type": "page", "title": title, "status": 1, "address": path})).await;
    assert!(made.code > 0, "{}", made.code);
    let made: serde_json::Value = serde_json::from_str(&made.body).unwrap();
    let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(addresses(id).await, [format!("/{path}")]);

    let count = |title: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE title = $1")
                .bind(title)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let second = unique("address");
    for (address, code) in [
        (json!(path), host_errors::ERR_ITEM_ADDRESS_TAKEN),
        (json!("/admin/x"), host_errors::ERR_ITEM_ADDRESS_TAKEN),
        (json!("/user/7"), host_errors::ERR_ITEM_ADDRESS_TAKEN),
        (json!(""), host_errors::ERR_ITEM_INVALID_FIELDS),
        (json!("two words"), host_errors::ERR_ITEM_INVALID_FIELDS),
        (json!("a?b"), host_errors::ERR_ITEM_INVALID_FIELDS),
        (json!(7), host_errors::ERR_PARAM_DESERIALIZE),
    ] {
        let body = json!({"type": "page", "title": second, "address": address});
        assert_eq!(save(body).await.code, code, "{address}");
    }
    assert_eq!(count(second.clone()).await, 0, "nothing was written");

    // An update keeps its own address, and may change it.
    assert!(save(json!({"id": id, "address": path})).await.code > 0);
    let moved = format!("{path}-moved");
    assert!(save(json!({"id": id, "address": moved})).await.code > 0);
    assert_eq!(addresses(id).await, [format!("/{moved}")]);

    // The one it gave up is free, and an update that asks for a taken one
    // changes nothing.
    let other = save(json!({"type": "page", "title": second, "address": path})).await;
    let other: serde_json::Value = serde_json::from_str(&other.body).unwrap();
    let other: Uuid = other["id"].as_str().unwrap().parse().unwrap();
    let refused = save(json!({"id": other, "title": "changed", "address": moved})).await;
    assert_eq!(refused.code, host_errors::ERR_ITEM_ADDRESS_TAKEN);
    assert_eq!(count(second.clone()).await, 1, "the title is as it was");

    // Without a right to edit the item there is no right to its address.
    let denied = json!({"id": other, "address": format!("{path}-stranger")}).to_string();
    let denied = run(
        &pool,
        UserContext::anonymous(),
        &items,
        "save-item",
        &denied,
        true,
        false,
    )
    .await;
    assert_eq!(denied.code, host_errors::ERR_ITEM_ACCESS_DENIED);
    assert_eq!(addresses(other).await, [format!("/{path}")]);

    for (item, title) in [(id, &title), (other, &second)] {
        trovato_kernel::models::UrlAlias::delete_by_source(&pool, &format!("/item/{item}"))
            .await
            .unwrap();
        forget(&pool, item, title).await;
    }
}

/// Of ten saves decided on one revision at once, one is written: the
/// comparison is made under the row's lock, not before it.
#[tokio::test]
async fn of_saves_expecting_one_revision_one_is_written() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let items = items_for(&pool);
    let made_as = unique("race");
    let created = json!({"type": "page", "title": made_as, "status": 0}).to_string();
    let created = run(&pool, admin(), &items, "save-item", &created, true, false).await;
    let created: serde_json::Value = serde_json::from_str(&created.body).unwrap();
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let revision: Uuid = got(&pool, &items, id).await["current_revision_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let mut saves = tokio::task::JoinSet::new();
    for n in 0..10 {
        let input = trovato_kernel::models::UpdateItem {
            title: Some(format!("race {n}")),
            status: None,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        let items = Arc::clone(&items);
        saves.spawn(async move { items.update_expecting(id, input, revision, &admin()).await });
    }
    let mut written = 0;
    for saved in saves.join_all().await {
        match saved {
            Ok(saved) => {
                assert!(saved.is_some());
                written += 1;
            }
            Err(e) => assert!(
                e.is::<trovato_kernel::models::item::RevisionChanged>(),
                "{e:#}"
            ),
        }
    }
    assert_eq!(written, 1);
    let revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM item_revision WHERE item_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(revisions, 2, "the one it was made with and the one written");
    forget(&pool, id, &made_as).await;
}

/// A guarded save is built from the revision it names, never from an older
/// copy the cache still holds: what the presave taps are given, and with it
/// the fields they send back, are that revision's. One whose revision is
/// already gone asks no presave tap at all.
#[tokio::test]
async fn a_guarded_save_is_built_from_the_revision_it_names() {
    use trovato_kernel::models::item::RevisionChanged;
    use trovato_kernel::models::{CreateItem, Item, UpdateItem};
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    ensure_tiw_log(&pool).await;
    let w = witnessed(&pool);
    let [first, edited, late] = ["first", "edited", "late"].map(|t| unique(&format!("guard {t}")));
    let input = CreateItem {
        item_type: "page".to_string(),
        title: first.clone(),
        author_id: Uuid::nil(),
        status: Some(0),
        promote: None,
        sticky: None,
        fields: Some(json!({})),
        stage_id: None,
        language: None,
        log: None,
    };
    let made = w.items.create(input, &admin()).await.expect("create");
    let change = |title: Option<&str>, status: Option<i16>| UpdateItem {
        author_id: None,
        created: None,
        stage_id: None,
        title: title.map(str::to_string),
        status,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
    };

    // Another server's edit, which this one's cache has not heard of.
    w.items.load(made.id).await.unwrap().expect("cached");
    Item::update(&pool, made.id, Uuid::nil(), change(Some(&edited), None))
        .await
        .unwrap()
        .expect("the edit");
    let stale = w.items.load(made.id).await.unwrap().expect("cached");
    assert_eq!(stale.title, first, "the cache holds the older copy");
    let now = Item::find_by_id(&pool, made.id)
        .await
        .unwrap()
        .and_then(|i| i.current_revision_id)
        .expect("a revision");

    let by = admin();
    let saved = w
        .items
        .update_expecting(made.id, change(None, Some(1)), now, &by)
        .await;
    let taps = taps_titled(&pool, &edited).await;

    let refused = w
        .items
        .update_expecting(made.id, change(Some(&late), None), now, &by)
        .await;
    let late_taps = taps_titled(&pool, &late).await;
    for title in [&first, &edited, &late] {
        forget(&pool, made.id, title).await;
    }
    assert_eq!(saved.expect("saved").expect("the item").title, edited);
    assert_eq!(taps, vec!["presave", "update", "update_index"]);
    assert!(refused.expect_err("refused").is::<RevisionChanged>());
    assert!(
        late_taps.is_empty(),
        "no tap for a refused save: {late_taps:?}"
    );
}

/// A plugin's save of a comment is held to the comment type's rules, with the
/// code and the message every other way in answers: neither a subject nor a
/// body is refused and nothing is written.
#[tokio::test]
async fn save_item_holds_a_comment_to_its_types_rules() {
    let pool = probe_pool().await;
    ensure_type(&pool, "page").await;
    let items = items_for(&pool);
    let host = seed_item(&pool, "page", Uuid::nil(), 1, json!({})).await;
    let comment = common::comments::Seed::new(host, Uuid::nil(), "Something")
        .store(&pool)
        .await;
    let save = |fields: serde_json::Value| {
        let (pool, items) = (pool.clone(), Arc::clone(&items));
        async move {
            let body = json!({"id": comment, "fields": fields}).to_string();
            run(&pool, admin(), &items, "save-item", &body, true, false)
                .await
                .code
        }
    };
    let body = |text: &str| json!({"body": {"value": text, "format": "plain_text"}});
    let empty = save(body(" ")).await;
    let edited = save(body("Something else")).await;
    let stored: String = sqlx::query_scalar("SELECT body FROM comment WHERE id = $1")
        .bind(comment)
        .fetch_one(&pool)
        .await
        .unwrap();
    for sql in [
        common::comments::REMOVE_ON,
        "DELETE FROM item WHERE id = $1",
    ] {
        sqlx::query(sql).bind(host).execute(&pool).await.unwrap();
    }
    assert_eq!(empty, host_errors::ERR_ITEM_INVALID_FIELDS);
    assert!(edited > 0, "{edited}");
    assert_eq!(stored, "Something else");
}

/// A plugin that writes a comment for somebody who may not open an item loses none
/// of the comment's links to it, whether it leaves the field out or clears it, and one
/// that may not change the field gets the same answer as where nothing is stored.
#[test]
fn save_item_keeps_the_links_its_user_is_not_shown() {
    use trovato_kernel::models::item_type::{CreateItemType, ItemType};
    common::run_test(async {
        let app = common::shared_app().await;
        let pool = &app.db;
        ensure_type(pool, "page").await;
        let comments = format!("b11kept_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let mut settings = trovato_kernel::content::comment_fields::base_settings();
        settings["fields"].as_array_mut().unwrap().push(json!({
            "field_name": "see", "field_type": "Link", "label": "See", "required": false,
            "cardinality": 1, "settings": {} }));
        let input = CreateItemType {
            type_name: comments.clone(),
            label: comments.clone(),
            description: None,
            has_title: Some(true),
            title_label: Some("Subject".to_string()),
            plugin: "core".to_string(),
            settings: Some(settings),
            kind: "comment".to_string(),
        };
        ItemType::upsert(pool, input).await.expect("a comment type");
        app.state.content_types().reload_from_db().await.unwrap();
        let host = seed_item(pool, "page", Uuid::nil(), 1, json!({})).await;
        let shut = seed_item(pool, "page", Uuid::nil(), 0, json!({})).await;
        let (db, held, named) = (pool.clone(), [host, shut], comments.clone());
        common::defer_cleanup(move || async move {
            let _ = sqlx::query(common::comments::REMOVE_ON)
                .bind(host)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(held.to_vec())
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(named)
                .execute(&db)
                .await;
        });
        let who = rightless_user(pool).await;
        let comment = common::comments::Seed::new(host, who, "said")
            .store(pool)
            .await;
        let secret = json!({ "target_item": shut, "title": "Merger with Acme" });
        let away = json!({ "uri": "https://example.com/", "title": "Away" });
        let body = json!({ "value": "said", "format": "plain_text" });
        let writer = UserContext::authenticated(
            who,
            vec![
                "access content".to_string(),
                "edit own comments".to_string(),
            ],
        );
        // Save `sent` over a comment that holds `stored`: the answer, and what it
        // holds then.
        let save = async |stored: Option<&serde_json::Value>, sent: serde_json::Value| {
            sqlx::query("UPDATE item SET type = $2, fields = (fields - 'see') || $3 WHERE id = $1")
                .bind(comment)
                .bind(&comments)
                .bind(stored.map_or(json!({}), |see| json!({ "see": see })))
                .execute(pool)
                .await
                .unwrap();
            app.state.items().invalidate(comment);
            let payload = json!({ "id": comment, "fields": sent }).to_string();
            let items = app.state.items();
            let who = writer.clone();
            let answer = run(pool, who, items, "save-item", &payload, true, false).await;
            let held: serde_json::Value = sqlx::query_scalar(
                "SELECT COALESCE(fields -> 'see', 'null') FROM item WHERE id = $1",
            )
            .bind(comment)
            .fetch_one(pool)
            .await
            .unwrap();
            (answer.code, held)
        };
        for (sent, expected) in [
            (json!({ "body": body }), &secret),
            (json!({ "body": body, "see": null }), &secret),
            (json!({ "body": body, "see": away }), &away),
            // Sent back as it was read before the item was hidden.
            (json!({ "body": body, "see": secret }), &secret),
        ] {
            let (code, held) = save(Some(&secret), sent.clone()).await;
            assert!(code > 0, "{sent}: {code}");
            assert_eq!(&held, expected, "{sent}");
        }
        for empty in [json!(null), json!(""), json!({}), json!([])] {
            let sent = json!({ "body": body, "see": empty });
            let (with, held) = save(Some(&secret), sent.clone()).await;
            let (without, none) = save(None, sent).await;
            assert!(with > 0 && without > 0, "{empty}: {with} {without}");
            assert_eq!((held, none), (secret.clone(), json!(null)), "{empty}");
        }
        let limit = trovato_kernel::content::field_limits::FieldLimits {
            view: false,
            edit: true,
        };
        app.state
            .content_types()
            .set_field_limits(&comments, &[("see".to_string(), limit)])
            .await
            .expect("limit the field");
        for empty in [json!(null), json!([])] {
            let sent = json!({ "body": body, "see": empty });
            let (with, held) = save(Some(&secret), sent.clone()).await;
            let (without, _) = save(None, sent).await;
            assert_eq!(with.min(0), without.min(0), "{empty}");
            assert_eq!(held, secret);
        }
    });
}

/// What a plugin is told of a menu link has none of the keys only the kernel reads,
/// whichever function it asks, the answer to its own save among them.
#[test]
fn no_answer_has_the_kernels_own_keys_of_a_menu_link() {
    common::run_test(async {
        let pool = probe_pool().await;
        let items = items_for(&pool);
        let link = items
            .create_menu_link(
                trovato_kernel::content::menu_link_kind::NewMenuLink::new(
                    "main",
                    "Told by the host",
                    json!({ "uri": format!("/told-{}", Uuid::now_v7().simple()) }),
                ),
                &admin(),
            )
            .await
            .expect("a menu link");
        let id = link.id;
        let cleanup = pool.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&cleanup)
                .await
                .expect("remove the link");
        });
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('_path', '/told', \
         '_plugin', 'trovato_blog', '_under', $1::text) WHERE id = $1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .expect("give it the kernel's keys");
        items.invalidate(id);

        let told = [
            ("get-item", id.to_string()),
            (
                "save-item",
                json!({ "id": id, "title": "Told again" }).to_string(),
            ),
            (
                "save-item",
                json!({ "id": id, "comment_mode": "closed" }).to_string(),
            ),
        ];
        let mut answers = Vec::new();
        for (function, payload) in &told {
            let answer = run(&pool, admin(), &items, function, payload, true, false).await;
            answers.push((*function, answer.code, answer.body));
        }
        let kept: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("the link");
        for (function, code, body) in answers {
            assert!(
                code > 0 && body.contains(&id.to_string()),
                "{function}: {code} {body}"
            );
            for key in ["_path", "_plugin", "_under"] {
                assert!(!body.contains(&format!("\"{key}\"")), "{function}: {body}");
            }
        }
        for key in ["_path", "_plugin", "_under"] {
            assert!(kept.get(key).is_some(), "{key} is still stored: {kept}");
        }
    });
}
