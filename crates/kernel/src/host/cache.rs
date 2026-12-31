//! Cache host functions for WASM plugins.
//!
//! Provides the shared Redis cache ([`crate::cache::CacheLayer`]; there is no
//! in-process tier, see that module) accessible from WASM plugins. Cache keys
//! are namespaced by plugin name and bin to prevent collisions:
//! `plugin:{plugin_name}:{bin}:{key}`. On a site in `host` mode (hosted
//! tenancy part 4) the site comes first, `plugin:{tenant_id}:{plugin_name}:{bin}:{key}`,
//! and so do the tags, so one site never reads or clears another's entries;
//! the default tenant keeps the format above byte for byte.
//!
//! When no cache service is available (background/test contexts), `get`
//! returns a cache miss and `set`/`invalidate-tag` are silent no-ops.

use anyhow::Result;
use wasmtime::Linker;

use uuid::Uuid;

use super::trace::TracedLinker;
use crate::models::tenant::DEFAULT_TENANT_ID;

use super::{read_string_from_memory, write_string_to_memory};
use crate::plugin::{PluginState, WasmtimeExt};

/// Default TTL for plugin cache entries (5 minutes).
const DEFAULT_TTL_SECS: u64 = 300;

/// The site part of a plugin cache name: `None` for no tenant and the
/// default tenant (the format every single site key has always had), the
/// site otherwise.
fn site(tenant: Option<Uuid>) -> Option<Uuid> {
    tenant.filter(|tenant| *tenant != DEFAULT_TENANT_ID)
}

/// The Redis key of a plugin's cache entry `key` in `bin` on `tenant`:
/// `plugin:{plugin_name}:{bin}:{key}`, or `plugin:{tenant}:{plugin_name}:{bin}:{key}`
/// on a site.
fn plugin_cache_key(tenant: Option<Uuid>, plugin_name: &str, bin: &str, key: &str) -> String {
    match site(tenant) {
        Some(tenant) => format!("plugin:{tenant}:{plugin_name}:{bin}:{key}"),
        None => format!("plugin:{plugin_name}:{bin}:{key}"),
    }
}

/// The kernel tag a plugin's cache tag `tag` becomes on `tenant`.
fn plugin_cache_tag(tenant: Option<Uuid>, plugin_name: &str, tag: &str) -> String {
    match site(tenant) {
        Some(tenant) => format!("plugin:{tenant}:{plugin_name}:{tag}"),
        None => format!("plugin:{plugin_name}:{tag}"),
    }
}

/// The Redis key `cache-api` uses for `plugin_name`'s `key` in `bin`, on the
/// site of the current request ([`crate::tenant_scope::tenant`]).
pub fn scoped_plugin_cache_key(plugin_name: &str, bin: &str, key: &str) -> String {
    plugin_cache_key(crate::tenant_scope::tenant(), plugin_name, bin, key)
}

/// The kernel tag `cache-api` uses for `plugin_name`'s `tag`, on the site of
/// the current request.
pub fn scoped_plugin_cache_tag(plugin_name: &str, tag: &str) -> String {
    plugin_cache_tag(crate::tenant_scope::tenant(), plugin_name, tag)
}

/// Register cache host functions.
pub fn register_cache_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // get(bin, key, out) -> i32 (bytes written or -1 for miss)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/cache-api",
            "get",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (bin_ptr, bin_len, key_ptr, key_len, out_ptr, out_max_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return -1;
                    };

                    let Ok(bin) = read_string_from_memory(&memory, &caller, bin_ptr, bin_len)
                    else {
                        return -1;
                    };

                    let Ok(key) = read_string_from_memory(&memory, &caller, key_ptr, key_len)
                    else {
                        return -1;
                    };

                    let Some(services) = caller.data().request.services() else {
                        return -1; // Cache miss — no services
                    };

                    let Some(ref cache) = services.cache else {
                        return -1; // Cache miss — no cache layer
                    };

                    let plugin_name = &caller.data().plugin_name;
                    let cache_key = scoped_plugin_cache_key(plugin_name, &bin, &key);

                    match cache.get_plain(&cache_key).await {
                        Some(value) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &value,
                        )
                        .unwrap_or(-1),
                        None => -1,
                    }
                })
            },
        )
        .into_anyhow()?;

    // set(bin, key, value, tags_json) -> void
    linker
        .func_wrap_async_traced(
            "trovato:kernel/cache-api",
            "set",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (bin_ptr, bin_len, key_ptr, key_len, value_ptr, value_len, tags_ptr, tags_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return;
                    };

                    let Ok(bin) = read_string_from_memory(&memory, &caller, bin_ptr, bin_len)
                    else {
                        return;
                    };
                    let Ok(key) = read_string_from_memory(&memory, &caller, key_ptr, key_len)
                    else {
                        return;
                    };
                    let Ok(value) = read_string_from_memory(&memory, &caller, value_ptr, value_len)
                    else {
                        return;
                    };
                    // Without its tags the entry could never be invalidated.
                    let Ok(tags_json) =
                        read_string_from_memory(&memory, &caller, tags_ptr, tags_len)
                    else {
                        return;
                    };

                    let Some(services) = caller.data().request.services() else {
                        return;
                    };
                    let Some(ref cache) = services.cache else {
                        return;
                    };

                    let plugin_name = &caller.data().plugin_name;
                    let cache_key = scoped_plugin_cache_key(plugin_name, &bin, &key);

                    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                    let prefixed_tags: Vec<String> = tags
                        .iter()
                        .map(|t| scoped_plugin_cache_tag(plugin_name, t))
                        .collect();
                    let tag_refs: Vec<&str> = prefixed_tags.iter().map(|s| s.as_str()).collect();

                    cache
                        .set_plain(&cache_key, &value, DEFAULT_TTL_SECS, &tag_refs)
                        .await;
                })
            },
        )
        .into_anyhow()?;

    // invalidate-tag(tag) -> void
    linker
        .func_wrap_async_traced(
            "trovato:kernel/cache-api",
            "invalidate-tag",
            |mut caller: wasmtime::Caller<'_, PluginState>, (tag_ptr, tag_len): (i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return;
                    };

                    let Ok(tag) = read_string_from_memory(&memory, &caller, tag_ptr, tag_len)
                    else {
                        return;
                    };

                    let Some(services) = caller.data().request.services() else {
                        return;
                    };
                    let Some(ref cache) = services.cache else {
                        return;
                    };

                    let plugin_name = &caller.data().plugin_name;
                    let prefixed_tag = scoped_plugin_cache_tag(plugin_name, &tag);

                    cache.invalidate_tag(&prefixed_tag).await;
                })
            },
        )
        .into_anyhow()?;

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use wasmtime::Engine;

    #[test]
    fn register_cache_succeeds() {
        let config = wasmtime::Config::new();
        let engine = Engine::new(&config).expect("valid engine config");
        let mut linker: Linker<PluginState> = Linker::new(&engine);

        let result = register_cache_functions(&mut linker);
        assert!(result.is_ok());
    }

    #[test]
    fn a_single_site_key_keeps_todays_format() {
        for tenant in [None, Some(DEFAULT_TENANT_ID)] {
            assert_eq!(
                plugin_cache_key(tenant, "blog", "render", "front"),
                "plugin:blog:render:front"
            );
            assert_eq!(
                plugin_cache_tag(tenant, "blog", "items"),
                "plugin:blog:items"
            );
        }
    }

    #[test]
    fn a_site_key_names_its_site_first() {
        let site = Uuid::now_v7();
        assert_eq!(
            plugin_cache_key(Some(site), "blog", "render", "front"),
            format!("plugin:{site}:blog:render:front")
        );
        assert_eq!(
            plugin_cache_tag(Some(site), "blog", "items"),
            format!("plugin:{site}:blog:items")
        );
        assert_ne!(
            plugin_cache_key(Some(site), "blog", "render", "front"),
            plugin_cache_key(Some(Uuid::now_v7()), "blog", "render", "front")
        );
    }
}
