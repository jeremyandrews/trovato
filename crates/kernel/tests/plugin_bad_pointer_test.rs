#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B504: a host call with one bad pointer fails as a whole, even when the
//! argument it names has a default the host could carry on with.
//!
//! Requires Postgres and Redis.

mod common;

use common::{defer_cleanup, owned_name, run_test, shared_app};
use serde_json::json;
use trovato_kernel::host;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::plugin::PluginState;
use trovato_kernel::tap::{RequestState, UserContext};
use wasmtime::{Engine, Linker, Module, Store};

/// Each export takes one pointer: `variables.get`'s default, `cache-api.set`'s
/// tags, `cache-api.get`'s output and `cache-api.invalidate-tag`'s tag.
const WAT: &str = r#"(module
  (import "trovato:kernel/variables" "get"
    (func $get (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/cache-api" "set"
    (func $set (param i32 i32 i32 i32 i32 i32 i32 i32)))
  (import "trovato:kernel/cache-api" "get"
    (func $read (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/cache-api" "invalidate-tag"
    (func $invalidate (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "name")
  (data (i32.const 8) "[\"tag\"] ")
  (func (export "variables_get") (param i32) (result i32)
    (call $get (i32.const 0) (i32.const 4) (local.get 0) (i32.const 8)
      (i32.const 1024) (i32.const 1024)))
  (func (export "cache_set") (param i32) (result i32)
    (call $set (i32.const 0) (i32.const 4) (i32.const 0) (i32.const 4)
      (i32.const 0) (i32.const 4) (local.get 0) (i32.const 8))
    (i32.const 0))
  (func (export "cache_get") (param i32) (result i32)
    (call $read (i32.const 0) (i32.const 4) (i32.const 0) (i32.const 4)
      (local.get 0) (i32.const 1024)))
  (func (export "cache_drop") (param i32) (result i32)
    (call $invalidate (local.get 0) (i32.const 3))
    (i32.const 0)))"#;

/// Call `export` as `plugin` with that pointer.
async fn call(plugin: &str, export: &str, pointer: i32) -> i32 {
    let services = shared_app().await.state.tap_services().clone();
    let request = RequestState::new(UserContext::anonymous(), services);
    let engine = Engine::default();
    let mut linker = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, WAT).expect("compile the guest");
    let mut store = Store::new(&engine, PluginState::new(request, plugin.to_string()));
    linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("instantiate the guest")
        .get_typed_func::<i32, i32>(&mut store, export)
        .unwrap()
        .call_async(&mut store, pointer)
        .await
        .expect("the guest returns")
}

#[test]
fn a_variable_read_with_a_bad_default_pointer_returns_nothing() {
    run_test(async {
        let (db, plugin) = (shared_app().await.db.clone(), owned_name("b504"));
        let key = format!("plugin.{plugin}.name");
        SiteConfig::set(&db, &key, json!("kept")).await.unwrap();
        defer_cleanup(move || async move {
            SiteConfig::delete(&db, &key).await.unwrap();
        });
        assert_eq!(call(&plugin, "variables_get", 8).await, 4);
        assert_eq!(call(&plugin, "variables_get", -1).await, 0);
    });
}

#[test]
fn a_cache_write_with_a_bad_tags_pointer_stores_nothing() {
    run_test(async {
        let plugin = owned_name("b504");
        let owner = plugin.clone();
        defer_cleanup(move || async move {
            call(&owner, "cache_drop", 10).await;
        });
        call(&plugin, "cache_set", -1).await;
        assert_eq!(call(&plugin, "cache_get", 1024).await, -1);
        call(&plugin, "cache_set", 8).await;
        assert_eq!(call(&plugin, "cache_get", 1024).await, 4);
    });
}
