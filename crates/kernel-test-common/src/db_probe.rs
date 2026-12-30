//! A probe that calls the real `db` host functions as a plugin would, under a
//! policy the test gives it.

use std::sync::Arc;

use serde_json::Value;
use trovato_kernel::host;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginState};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use wasmtime::{Engine, Linker, Module, Store};

use crate::shared_app;

/// A module that calls `trovato:kernel/db` `func` once with `args`, and with an
/// output buffer when the call has one.
fn probe_wat(func: &str, args: &[&str], out: bool) -> String {
    let (mut data, mut params, mut pushes) = (String::new(), String::new(), String::new());
    let mut offset = 0usize;
    for arg in args {
        let bytes: String = arg.bytes().map(|b| format!("\\{b:02x}")).collect();
        data.push_str(&format!("  (data (i32.const {offset}) \"{bytes}\")\n"));
        params.push_str(" i32 i32");
        pushes.push_str(&format!(" (i32.const {offset}) (i32.const {})", arg.len()));
        offset += arg.len();
    }
    let (result, widen) = if out {
        params.push_str(" i32 i32");
        pushes.push_str(" (i32.const 524288) (i32.const 262144)");
        ("i32", "i64.extend_i32_s ")
    } else {
        ("i64", "")
    };
    let call = format!("(call $f{pushes})");
    let body = if widen.is_empty() {
        call
    } else {
        format!("({widen}{call})")
    };
    format!(
        "(module\n  (import \"trovato:kernel/db\" \"{func}\" (func $f (param{params}) (result {result})))\n  \
         (memory (export \"memory\") 16)\n{data}  (func (export \"run\") (result i64) {body}))"
    )
}

/// What the host answered `func(args)` for a plugin holding `policy`.
pub async fn call(policy: &DbPolicy, func: &str, args: &[&str], out: bool) -> i64 {
    let services = shared_app().await.state.tap_services().clone();
    call_within(policy, ResourceLimits::default(), services, func, args, out)
        .await
        .0
}

/// [`call`] under `limits`, on the database of `services`, with what the host
/// wrote to the output buffer.
pub async fn call_within(
    policy: &DbPolicy,
    limits: ResourceLimits,
    services: RequestServices,
    func: &str,
    args: &[&str],
    out: bool,
) -> (i64, String) {
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, probe_wat(func, args, out)).expect("compile probe");
    let state = PluginState::with_db_policy(
        RequestState::new(UserContext::anonymous(), services),
        policy.plugin_name().to_string(),
        Arc::new(policy.clone()),
        limits,
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("the probe instantiates against the kernel linker");
    let code = instance
        .get_typed_func::<(), i64>(&mut store, "run")
        .unwrap()
        .call_async(&mut store, ())
        .await
        .expect("run completes");
    let mut written = Vec::new();
    if out && code > 0 {
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        written.resize(usize::try_from(code).unwrap(), 0);
        memory.read(&store, 524_288, &mut written).unwrap();
    }
    (
        code,
        String::from_utf8(written).expect("the host wrote UTF-8"),
    )
}

/// What `query-raw` answered: the length of its rows, or an error code.
pub async fn query_raw(policy: &DbPolicy, sql: &str, params: &Value) -> i64 {
    call(policy, "query-raw", &[sql, &params.to_string()], true).await
}

/// What `execute-raw` answered: the rows it changed, or an error code.
pub async fn execute_raw(policy: &DbPolicy, sql: &str) -> i64 {
    call(policy, "execute-raw", &[sql, "[]"], false).await
}
