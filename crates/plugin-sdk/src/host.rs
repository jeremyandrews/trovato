//! Host function bindings for calling kernel services from WASM plugins.
//!
//! These functions are only usable when compiled for `wasm32` targets.
//! On native targets, stub implementations are provided for testing.

/// Maximum output buffer size for host function results (256KB).
///
/// If a host function fills the entire buffer, the SDK returns
/// [`crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED`] rather than
/// silently returning truncated data. Plugins should reduce result set
/// size (add SQL LIMIT) or paginate.
#[cfg(target_arch = "wasm32")]
const MAX_OUTPUT_BUFFER: usize = 256 * 1024;

/// Output buffer size for [`invoke`] and [`query`] results (1 MiB).
///
/// Matches the kernel's frozen 1 MiB payload/result cap (FR-4a), so any result
/// the host is willing to return fits without truncation; a page of 100 item
/// rows can pass the 256 KiB every other call gets.
#[cfg(target_arch = "wasm32")]
const INVOKE_MAX_BUFFER: usize = 1_048_576;

// --------------------------------------------------------------------------
// WASM extern declarations — available only when compiling for wasm32
// --------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/db")]
unsafe extern "C" {
    #[link_name = "execute-raw"]
    fn __db_execute_raw(sql_ptr: i32, sql_len: i32, params_ptr: i32, params_len: i32) -> i64;

    #[link_name = "search-index-enqueue"]
    fn __db_search_index_enqueue(ids_ptr: i32, ids_len: i32) -> i64;

    #[link_name = "query-raw"]
    fn __db_query_raw(
        sql_ptr: i32,
        sql_len: i32,
        params_ptr: i32,
        params_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/ai-api")]
unsafe extern "C" {
    #[link_name = "ai-request"]
    fn __ai_request(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/http")]
unsafe extern "C" {
    #[link_name = "request"]
    fn __http_request(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "http-open"]
    fn __http_open(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "http-read"]
    fn __http_read(handle: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "http-close"]
    fn __http_close(handle: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/logging")]
unsafe extern "C" {
    #[link_name = "log"]
    fn __log(
        level_ptr: i32,
        level_len: i32,
        plugin_ptr: i32,
        plugin_len: i32,
        msg_ptr: i32,
        msg_len: i32,
    );
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/queue")]
unsafe extern "C" {
    #[link_name = "push"]
    fn __queue_push(
        queue_name_ptr: i32,
        queue_name_len: i32,
        payload_ptr: i32,
        payload_len: i32,
    ) -> i32;

    #[link_name = "push-to"]
    fn __queue_push_to(
        owner_ptr: i32,
        owner_len: i32,
        queue_name_ptr: i32,
        queue_name_len: i32,
        payload_ptr: i32,
        payload_len: i32,
    ) -> i32;

    #[link_name = "enqueue"]
    fn __queue_enqueue(
        queue_name_ptr: i32,
        queue_name_len: i32,
        payload_ptr: i32,
        payload_len: i32,
        opts_ptr: i32,
        opts_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/mail")]
unsafe extern "C" {
    #[link_name = "send-to-site-contacts"]
    fn __mail_send_to_site_contacts(req_ptr: i32, req_len: i32) -> i32;

    #[link_name = "send-to-user"]
    fn __mail_send_to_user(req_ptr: i32, req_len: i32) -> i32;

    #[link_name = "send-to-address"]
    fn __mail_send_to_address(req_ptr: i32, req_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/crypto-api")]
unsafe extern "C" {
    #[link_name = "sha256"]
    fn __crypto_sha256(data_ptr: i32, data_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "hmac-sha256"]
    fn __crypto_hmac_sha256(
        key_ptr: i32,
        key_len: i32,
        msg_ptr: i32,
        msg_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;

    #[link_name = "random-bytes"]
    fn __crypto_random_bytes(len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "constant-time-eq"]
    fn __crypto_constant_time_eq(a_ptr: i32, a_len: i32, b_ptr: i32, b_len: i32) -> i32;

    #[link_name = "sign-jwt-es256"]
    fn __crypto_sign_jwt_es256(
        key_ref_ptr: i32,
        key_ref_len: i32,
        header_ptr: i32,
        header_len: i32,
        claims_ptr: i32,
        claims_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/plugin-api")]
unsafe extern "C" {
    #[link_name = "invoke"]
    fn __plugin_invoke(
        plugin_ptr: i32,
        plugin_len: i32,
        fn_ptr: i32,
        fn_len: i32,
        payload_ptr: i32,
        payload_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i64;

    #[link_name = "plugin-exists"]
    fn __plugin_exists(name_ptr: i32, name_len: i32) -> i32;

    #[link_name = "caller"]
    fn __plugin_caller(out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/user-api")]
unsafe extern "C" {
    #[link_name = "current-user-id"]
    fn __current_user_id(out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "current-user-has-permission"]
    fn __current_user_has_permission(perm_ptr: i32, perm_len: i32) -> i32;

    #[link_name = "load-users"]
    fn __load_users(ids_ptr: i32, ids_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "find-user-by-name"]
    fn __find_user_by_name(name_ptr: i32, name_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "find-users-by-name-prefix"]
    fn __find_users_by_name_prefix(
        prefix_ptr: i32,
        prefix_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/text-format")]
unsafe extern "C" {
    #[link_name = "filter-text"]
    fn __filter_text(
        text_ptr: i32,
        text_len: i32,
        format_ptr: i32,
        format_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/doc-convert")]
unsafe extern "C" {
    #[link_name = "convert-file"]
    fn __doc_convert_file(
        id_ptr: i32,
        id_len: i32,
        opt_ptr: i32,
        opt_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/message")]
unsafe extern "C" {
    #[link_name = "message-send"]
    fn __message_send(
        to_ptr: i32,
        to_len: i32,
        body_ptr: i32,
        body_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/group-api")]
unsafe extern "C" {
    #[link_name = "is-member"]
    fn __group_is_member(g_ptr: i32, g_len: i32) -> i32;
    #[link_name = "has-permission"]
    fn __group_has_permission(g_ptr: i32, g_len: i32, p_ptr: i32, p_len: i32) -> i32;
    #[link_name = "allows"]
    fn __group_allows(i_ptr: i32, i_len: i32, o_ptr: i32, o_len: i32) -> i32;
    #[link_name = "member-roles"]
    fn __group_member_roles(g_ptr: i32, g_len: i32, out_ptr: i32, out_max: i32) -> i32;
    #[link_name = "my-groups"]
    fn __group_my_groups(offset: i32, limit: i32, out_ptr: i32, out_max: i32) -> i32;
    #[link_name = "group-members"]
    fn __group_members(
        g_ptr: i32,
        g_len: i32,
        offset: i32,
        limit: i32,
        out_ptr: i32,
        out_max: i32,
    ) -> i32;
    #[link_name = "add-relationship"]
    fn __group_add_relationship(
        g_ptr: i32,
        g_len: i32,
        r_ptr: i32,
        r_len: i32,
        out_ptr: i32,
        out_max: i32,
    ) -> i32;
    #[link_name = "remove-relationship"]
    fn __group_remove_relationship(g_ptr: i32, g_len: i32, r_ptr: i32, r_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/vote")]
unsafe extern "C" {
    #[link_name = "cast"]
    fn __vote_cast(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
    #[link_name = "retract"]
    fn __vote_retract(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/vocabulary")]
unsafe extern "C" {
    #[link_name = "create-owned"]
    fn __create_owned_vocabulary(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32)
    -> i32;
    #[link_name = "list-owned"]
    fn __list_owned_vocabularies(
        type_ptr: i32,
        type_len: i32,
        id_ptr: i32,
        id_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
    #[link_name = "find-tags"]
    fn __find_tags(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
    #[link_name = "add-tag"]
    fn __add_tag(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/timer")]
unsafe extern "C" {
    #[link_name = "set"]
    fn __timer_set(req_ptr: i32, req_len: i32) -> i32;
    #[link_name = "cancel"]
    fn __timer_cancel(name_ptr: i32, name_len: i32) -> i32;
    #[link_name = "get"]
    fn __timer_get(name_ptr: i32, name_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/geo")]
unsafe extern "C" {
    #[link_name = "geocode"]
    fn __geo_geocode(req_ptr: i32, req_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/query")]
unsafe extern "C" {
    #[link_name = "run"]
    fn __query_run(
        def_ptr: i32,
        def_len: i32,
        opt_ptr: i32,
        opt_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/item-api")]
unsafe extern "C" {
    #[link_name = "get-item"]
    fn __item_get(id_ptr: i32, id_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "save-item"]
    fn __item_save(item_ptr: i32, item_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "delete-item"]
    fn __item_delete(id_ptr: i32, id_len: i32) -> i32;

    #[link_name = "query-items"]
    fn __item_query(query_ptr: i32, query_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "search-items"]
    fn __item_search(query_ptr: i32, query_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/variables")]
unsafe extern "C" {
    #[link_name = "get"]
    fn __variables_get(
        name_ptr: i32,
        name_len: i32,
        default_ptr: i32,
        default_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;

    #[link_name = "set"]
    fn __variables_set(name_ptr: i32, name_len: i32, value_ptr: i32, value_len: i32) -> i32;
}

// --------------------------------------------------------------------------
// Ergonomic wrappers
// --------------------------------------------------------------------------

/// Call an `item-api` function that writes JSON into an output buffer, and
/// parse what it wrote.
#[cfg(target_arch = "wasm32")]
fn item_call<T: serde::de::DeserializeOwned>(call: impl FnOnce(i32, i32) -> i32) -> Result<T, i32> {
    item_call_sized(MAX_OUTPUT_BUFFER, call)
}

/// [`item_call`] with an output buffer of `size` bytes, for a call whose answer
/// is known to be larger than the default.
#[cfg(target_arch = "wasm32")]
fn item_call_sized<T: serde::de::DeserializeOwned>(
    size: usize,
    call: impl FnOnce(i32, i32) -> i32,
) -> Result<T, i32> {
    let mut buf = vec![0u8; size];
    let result = call(buf.as_mut_ptr() as i32, buf.len() as i32);
    if result < 0 {
        return Err(result);
    }
    let len = result as usize;
    if len >= size {
        return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
    }
    buf.truncate(len);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Run a Gather definition for the request's viewer, stages and language.
///
/// `definition` is a Gather `QueryDefinition`, the JSON a gather is stored as;
/// `options` is `{"page", "per_page", "url_args"}`, every key optional
/// (`per_page` defaults to 20 and is at most 100). A definition over `item`
/// reads only what the viewer may see, on the request's stages, in its
/// language, and each row carries `url`; a filter on `url` looks an item up by
/// the address it is served at. A definition over one of the plugin's own
/// tables reads it as it is. Declare `query` in `host_interfaces`; from cron or a
/// queue worker a content read needs `item_background`. See
/// `docs/design/plugin-query-surface.md`.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Query":
/// [`ERR_TABLE_NOT_DECLARED`](crate::host_errors::ERR_TABLE_NOT_DECLARED),
/// [`ERR_QUERY_INVALID`](crate::host_errors::ERR_QUERY_INVALID),
/// [`ERR_QUERY_BOUND`](crate::host_errors::ERR_QUERY_BOUND),
/// [`ERR_ITEM_BACKGROUND_DENIED`](crate::host_errors::ERR_ITEM_BACKGROUND_DENIED).
#[cfg(target_arch = "wasm32")]
pub fn query(
    definition: &serde_json::Value,
    options: &serde_json::Value,
) -> Result<crate::types::QueryResult, i32> {
    let def =
        serde_json::to_string(definition).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let opt = serde_json::to_string(options).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; INVOKE_MAX_BUFFER];
    let result = unsafe {
        __query_run(
            def.as_ptr() as i32,
            def.len() as i32,
            opt.as_ptr() as i32,
            opt.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    let len = result as usize;
    if len >= INVOKE_MAX_BUFFER {
        return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
    }
    buf.truncate(len);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Load an item by id, as the user the plugin is acting for.
///
/// `Ok(None)` when the item does not exist **or** the user may not view it; the
/// two are one answer on purpose. Fields the user may not view are dropped.
/// From cron or a queue worker the plugin needs `item_background`.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API".
#[cfg(target_arch = "wasm32")]
pub fn get_item(id: &str) -> Result<Option<crate::types::Item>, i32> {
    item_call(|out, max| unsafe { __item_get(id.as_ptr() as i32, id.len() as i32, out, max) })
}

/// Create or update an item through the kernel's item service, exactly as a
/// person's edit would: the item write taps fire on the other plugins, the
/// field and publish gates apply, and the item cache is refreshed.
///
/// `item` is a JSON object. With a non-nil `"id"` it is an update of `title`,
/// `status`, `fields` and `log`, whichever are present; `Ok(None)` means no
/// item has that id. Without one it is a create, which needs `"type"` and
/// takes `title`, `status`, `fields`, `log` and `language`.
///
/// An update may carry `"expected_revision_id"`, the `current_revision_id` of
/// the item as [`get_item`] returned it: it is written only while that is
/// still the item's latest revision, compared under the lock the save itself
/// takes. Use it for a save decided on what the item said some time ago, such
/// as a verdict that took a queue job to reach: reading the item again and then
/// saving would leave a moment in which somebody's edit is overwritten.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API". A refusal is
/// [`crate::host_errors::ERR_ITEM_ACCESS_DENIED`]; an item saved since the
/// expected revision is [`crate::host_errors::ERR_ITEM_CHANGED`].
#[cfg(target_arch = "wasm32")]
pub fn save_item(item: &serde_json::Value) -> Result<Option<crate::types::Item>, i32> {
    let json = serde_json::to_string(item).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    item_call(|out, max| unsafe { __item_save(json.as_ptr() as i32, json.len() as i32, out, max) })
}

/// Delete an item through the kernel's item service; `tap_item_delete` fires on
/// the other plugins.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API". An id that names
/// no item is [`crate::host_errors::ERR_ITEM_NOT_FOUND`].
#[cfg(target_arch = "wasm32")]
pub fn delete_item(id: &str) -> Result<(), i32> {
    let result = unsafe { __item_delete(id.as_ptr() as i32, id.len() as i32) };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Search the site as the user the plugin is acting for (B257), with the
/// access checks the `/search` page applies: no result is returned that the
/// user could not see there, and `total` counts after those checks.
///
/// `request` is a JSON object: `query` (required, the text a visitor would
/// type), `types` (content type names; unknown ones are ignored), `item_ids`
/// (only these items, for example one group's; at most 10,000, more is
/// [`ERR_ITEM_SEARCH_IDS_TOO_MANY`](crate::host_errors::ERR_ITEM_SEARCH_IDS_TOO_MANY),
/// never truncated), `sort` (`relevance` by default, `newest`, `oldest`,
/// `title`), `offset` and `limit` (default 10, at most 50).
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API". A user without
/// `search content` and `access content` is
/// [`ERR_ITEM_ACCESS_DENIED`](crate::host_errors::ERR_ITEM_ACCESS_DENIED).
/// `query` may be 1000 bytes long and hold 32 different words and phrases: a longer one is
/// [`ERR_PARAM_DESERIALIZE`](crate::host_errors::ERR_PARAM_DESERIALIZE).
#[cfg(target_arch = "wasm32")]
pub fn search_items(request: &serde_json::Value) -> Result<crate::types::SearchHits, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    item_call(|out, max| unsafe {
        __item_search(json.as_ptr() as i32, json.len() as i32, out, max)
    })
}

/// Search (stub for native testing, always no results).
#[cfg(not(target_arch = "wasm32"))]
pub fn search_items(_request: &serde_json::Value) -> Result<crate::types::SearchHits, i32> {
    Ok(crate::types::SearchHits::default())
}

/// List items the user the plugin is acting for may view.
///
/// `query` is a JSON object with optional `type`, `status`, `limit` (at most
/// 100, default 50) and `offset`. Only the request's read stages are listed
/// (Live outside a plugin route), newest change first, ties broken by id. A
/// page can come back shorter than `limit`: items the user may not view are
/// left out, not counted. For a listing, [`query`] sorts, joins, pages and
/// returns each row's URL.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API".
#[cfg(target_arch = "wasm32")]
pub fn query_items(query: &serde_json::Value) -> Result<Vec<crate::types::Item>, i32> {
    let json = serde_json::to_string(query).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    item_call(|out, max| unsafe { __item_query(json.as_ptr() as i32, json.len() as i32, out, max) })
}

/// Run a Gather definition (stub for native testing, always an empty page).
#[cfg(not(target_arch = "wasm32"))]
pub fn query(
    _definition: &serde_json::Value,
    _options: &serde_json::Value,
) -> Result<crate::types::QueryResult, i32> {
    Ok(crate::types::QueryResult::default())
}

/// Load an item (stub for native testing, always `Ok(None)`).
#[cfg(not(target_arch = "wasm32"))]
pub fn get_item(_id: &str) -> Result<Option<crate::types::Item>, i32> {
    Ok(None)
}

/// Save an item (stub for native testing, always `Ok(None)`).
#[cfg(not(target_arch = "wasm32"))]
pub fn save_item(_item: &serde_json::Value) -> Result<Option<crate::types::Item>, i32> {
    Ok(None)
}

/// Delete an item (stub for native testing, always succeeds).
#[cfg(not(target_arch = "wasm32"))]
pub fn delete_item(_id: &str) -> Result<(), i32> {
    Ok(())
}

/// List items (stub for native testing, always empty).
#[cfg(not(target_arch = "wasm32"))]
pub fn query_items(_query: &serde_json::Value) -> Result<Vec<crate::types::Item>, i32> {
    Ok(Vec::new())
}

/// Execute a DML statement (INSERT, UPDATE, DELETE), return rows affected.
///
/// The kernel rejects DDL statements (CREATE, DROP, ALTER, TRUNCATE, GRANT, REVOKE).
///
/// # Errors
///
/// Returns the host error code (negative i32) on failure.
#[cfg(target_arch = "wasm32")]
pub fn execute_raw(sql: &str, params: &[serde_json::Value]) -> Result<u64, i32> {
    let params_json =
        serde_json::to_string(params).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result = unsafe {
        __db_execute_raw(
            sql.as_ptr() as i32,
            sql.len() as i32,
            params_json.as_ptr() as i32,
            params_json.len() as i32,
        )
    };
    if result < 0 {
        Err(result as i32)
    } else {
        Ok(result as u64)
    }
}

/// Queue items for the static search index.
///
/// A write to the `item`, `comment` or `url_alias` tables, raw SQL included,
/// is queued by the database in the write's own transaction, and needs no
/// call. **The rule for plugins:** call this, after the change, when your
/// plugin changes something else that decides what an item's search page
/// holds, typically data of its own that its `tap_field_access` reads (the
/// index is built as the anonymous visitor). Cron then rewrites only those
/// items' part of the index, within one cron pass. Queuing twice is harmless,
/// and so is queuing an id that is not, or is no longer, searchable (it is
/// simply taken out of the index).
///
/// Without this call such a change is invisible to search until the next full
/// rebuild.
///
/// Needs the `db` host interface. At most 10,000 ids per call. Returns how
/// many were queued.
///
/// # Errors
///
/// [`ERR_PARAM_DESERIALIZE`](crate::host_errors::ERR_PARAM_DESERIALIZE) when
/// an id is not a UUID,
/// [`ERR_DB_BATCH_TOO_LARGE`](crate::host_errors::ERR_DB_BATCH_TOO_LARGE)
/// past 10,000, [`ERR_SQL_FAILED`](crate::host_errors::ERR_SQL_FAILED) when
/// the queue cannot be written.
#[cfg(target_arch = "wasm32")]
pub fn search_index_enqueue(item_ids: &[&str]) -> Result<u64, i32> {
    let json =
        serde_json::to_string(item_ids).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result = unsafe { __db_search_index_enqueue(json.as_ptr() as i32, json.len() as i32) };
    if result < 0 {
        Err(result as i32)
    } else {
        Ok(result as u64)
    }
}

/// Queue items for the static search index (stub for native testing: queues
/// nothing and reports every id queued).
#[cfg(not(target_arch = "wasm32"))]
pub fn search_index_enqueue(item_ids: &[&str]) -> Result<u64, i32> {
    Ok(item_ids.len() as u64)
}

/// Execute a SELECT query, return JSON result string.
///
/// The kernel only allows SELECT and WITH statements.
///
/// # Errors
///
/// Returns the host error code (negative i32) on failure.
#[cfg(target_arch = "wasm32")]
pub fn query_raw(sql: &str, params: &[serde_json::Value]) -> Result<String, i32> {
    let params_json =
        serde_json::to_string(params).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __db_query_raw(
            sql.as_ptr() as i32,
            sql.len() as i32,
            params_json.as_ptr() as i32,
            params_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        let len = result as usize;
        if len >= MAX_OUTPUT_BUFFER {
            return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
        }
        buf.truncate(len);
        String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
    }
}

/// Make an outbound HTTP request through the kernel.
///
/// The kernel executes the request on the plugin's behalf, enforcing
/// timeouts and security restrictions. Plugins cannot make direct
/// network calls from WASM.
///
/// # Errors
///
/// Returns the host error code (negative i32) on failure. See
/// [`crate::host_errors`] for HTTP-specific error codes (`ERR_HTTP_*`).
#[cfg(target_arch = "wasm32")]
pub fn http_request(
    request: &crate::types::HttpRequest,
) -> Result<crate::types::HttpResponse, i32> {
    let request_json =
        serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __http_request(
            request_json.as_ptr() as i32,
            request_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        let len = result as usize;
        if len >= MAX_OUTPUT_BUFFER {
            return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
        }
        buf.truncate(len);
        let json = String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)?;
        serde_json::from_str(&json).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
    }
}

/// Maximum bytes a single [`http_read`] draws from the kernel — the 64 KB tap
/// I/O buffer. The kernel never returns more than this per read regardless of the
/// buffer size passed, so a larger buffer buys nothing.
pub const HTTP_READ_CHUNK: usize = 64 * 1024;

/// Open a streaming HTTP fetch through the kernel (P11e / D-49; metadata p11j /
/// G-HTTP-META).
///
/// Additive companion to [`http_request`] for response bodies too large to buffer
/// whole in WASM memory (article HTML routinely exceeds 1 MB). Returns an
/// [`HttpOpenResponse`](crate::types::HttpOpenResponse) carrying the streaming
/// `handle` plus the response `status` and `headers` — the same status/header
/// representation as the one-shot [`http_request`], so conditional GET works on
/// the streaming path (a `304` is distinguishable from an empty `200`, and a
/// fresh `ETag`/`Last-Modified` is readable). Call [`http_read`] on the handle
/// repeatedly until it returns an empty slice (EOF), then [`http_close`] the
/// handle. A `304` response has no body, so the first [`http_read`] returns EOF
/// immediately. The kernel applies the same SSRF fence as [`http_request`] on
/// open and bounds the total bytes transferred by the plugin's
/// manifest-declared, kernel-capped total-transfer ceiling.
///
/// The handle is scoped to the current tap invocation and cannot be used from a
/// later or concurrent call.
///
/// # Errors
///
/// Returns the host error code (negative i32) on failure. See
/// [`crate::host_errors`] for the streaming-specific `ERR_HTTP_*` codes;
/// `ERR_HTTP_RESPONSE_TOO_LARGE` is returned if the response metadata (a
/// pathologically large header block) does not fit the output buffer.
#[cfg(target_arch = "wasm32")]
pub fn http_open(
    request: &crate::types::HttpRequest,
) -> Result<crate::types::HttpOpenResponse, i32> {
    let request_json =
        serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __http_open(
            request_json.as_ptr() as i32,
            request_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        let len = result as usize;
        if len >= MAX_OUTPUT_BUFFER {
            return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
        }
        buf.truncate(len);
        let json = String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)?;
        serde_json::from_str(&json).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
    }
}

/// Read up to 64 KB of the next body bytes from an open streaming handle
/// (P11e / D-49).
///
/// Returns the bytes read; an **empty** vector signals EOF. The kernel caps each
/// read at [`HTTP_READ_CHUNK`] (the tap I/O buffer) regardless of demand, so the
/// caller loops until it gets an empty slice.
///
/// # Errors
///
/// Returns the host error code (negative i32) on failure — an unknown or closed
/// handle, a read timeout, a network error, or the total-transfer ceiling being
/// exceeded. See [`crate::host_errors`].
#[cfg(target_arch = "wasm32")]
pub fn http_read(handle: u32) -> Result<Vec<u8>, i32> {
    let mut buf = vec![0u8; HTTP_READ_CHUNK];
    let n = unsafe { __http_read(handle as i32, buf.as_mut_ptr() as i32, buf.len() as i32) };
    if n < 0 {
        Err(n)
    } else {
        buf.truncate(n as usize);
        Ok(buf)
    }
}

/// Close a streaming handle, releasing its connection (P11e / D-49).
///
/// # Errors
///
/// Returns [`crate::host_errors::ERR_HTTP_HANDLE_INVALID`] if the handle is
/// unknown or already closed.
#[cfg(target_arch = "wasm32")]
pub fn http_close(handle: u32) -> Result<(), i32> {
    let result = unsafe { __http_close(handle as i32) };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Push a job onto a named plugin queue.
///
/// The kernel associates the job with the calling plugin automatically.
/// The cron task will drain the queue and call `tap_queue_worker` with
/// each job's payload.
///
/// # Errors
///
/// Returns a negative error code if the kernel rejects the push (bad JSON,
/// DB error, etc.).
#[cfg(target_arch = "wasm32")]
pub fn queue_push(queue_name: &str, payload: &serde_json::Value) -> Result<(), i32> {
    let payload_json =
        serde_json::to_string(payload).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result = unsafe {
        __queue_push(
            queue_name.as_ptr() as i32,
            queue_name.len() as i32,
            payload_json.as_ptr() as i32,
            payload_json.len() as i32,
        )
    };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Push a job onto a named plugin queue (stub for native testing, always succeeds).
#[cfg(not(target_arch = "wasm32"))]
pub fn queue_push(_queue_name: &str, _payload: &serde_json::Value) -> Result<(), i32> {
    Ok(())
}

/// Push a job into a queue another plugin has shared with the caller (B81a).
///
/// The owner lists the caller in the `shared_with` of its `tap_queue_info`
/// entry. The job drains under the owner's claim and width and reaches its
/// `tap_queue_worker` as `{ "sender": <caller>, "queue": <queue_name>,
/// "payload": <payload> }`; the sender is set by the kernel.
///
/// # Errors
///
/// Returns [`crate::host_errors::ERR_QUEUE_PUSH_REFUSED`] when the owner is not
/// loaded, does not declare the queue, or does not list the caller, and
/// another negative host error code if serialization fails or the insert does.
#[cfg(target_arch = "wasm32")]
pub fn queue_push_to(
    owner: &str,
    queue_name: &str,
    payload: &serde_json::Value,
) -> Result<(), i32> {
    let payload_json =
        serde_json::to_string(payload).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result = unsafe {
        __queue_push_to(
            owner.as_ptr() as i32,
            owner.len() as i32,
            queue_name.as_ptr() as i32,
            queue_name.len() as i32,
            payload_json.as_ptr() as i32,
            payload_json.len() as i32,
        )
    };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Push into another plugin's shared queue (stub for native testing, always
/// succeeds).
#[cfg(not(target_arch = "wasm32"))]
pub fn queue_push_to(
    _owner: &str,
    _queue_name: &str,
    _payload: &serde_json::Value,
) -> Result<(), i32> {
    Ok(())
}

/// Push a job onto a named plugin queue with options (P11d / D-48).
///
/// Additive companion to [`queue_push`]: carries an optional priority (higher
/// values drain first) and an optional delay (seconds to defer the first
/// attempt) via [`crate::types::QueueOptions`]. The kernel associates the job
/// with the calling plugin automatically and applies v2 retry/backoff/
/// dead-letter semantics regardless of entry point.
///
/// # Errors
///
/// Returns a negative host error code (see [`crate::host_errors`]) if
/// serialization fails or the kernel rejects the enqueue (bad JSON, DB error).
#[cfg(target_arch = "wasm32")]
pub fn queue_enqueue(
    queue_name: &str,
    payload: &serde_json::Value,
    opts: &crate::types::QueueOptions,
) -> Result<(), i32> {
    let payload_json =
        serde_json::to_string(payload).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let opts_json =
        serde_json::to_string(opts).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result = unsafe {
        __queue_enqueue(
            queue_name.as_ptr() as i32,
            queue_name.len() as i32,
            payload_json.as_ptr() as i32,
            payload_json.len() as i32,
            opts_json.as_ptr() as i32,
            opts_json.len() as i32,
        )
    };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Push a job with options (stub for native testing, always succeeds).
#[cfg(not(target_arch = "wasm32"))]
pub fn queue_enqueue(
    _queue_name: &str,
    _payload: &serde_json::Value,
    _opts: &crate::types::QueueOptions,
) -> Result<(), i32> {
    Ok(())
}

/// The mail request as it crosses the boundary: JSON, with attachment bytes
/// base64-encoded because JSON has no byte string.
#[derive(serde::Serialize)]
struct MailRequestWire<'a> {
    subject: &'a str,
    body: &'a str,
    attachments: Vec<MailAttachmentWire<'a>>,
    /// Left out when absent, so a request without one is byte for byte what
    /// it was before the field existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<&'a str>,
}

/// One attachment on the wire.
#[derive(serde::Serialize)]
struct MailAttachmentWire<'a> {
    filename: &'a str,
    content_type: &'a str,
    bytes_base64: String,
}

/// Build the wire form of a mail request. Separated from the send so it can be
/// tested off-wasm, where the host function does not exist.
fn mail_request_json(
    subject: &str,
    body: &str,
    attachments: &[crate::types::MailAttachment],
    reply_to: Option<&str>,
) -> Result<String, i32> {
    let wire = MailRequestWire {
        subject,
        body,
        reply_to,
        attachments: attachments
            .iter()
            .map(|a| MailAttachmentWire {
                filename: &a.filename,
                content_type: &a.content_type,
                bytes_base64: base64_encode(&a.bytes),
            })
            .collect(),
    };
    serde_json::to_string(&wire).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)
}

/// Send a message to the site's configured contact address.
///
/// **The recipient is not a parameter, deliberately.** The kernel sends to the
/// site's own `site_mail` address and nowhere else, so this cannot be used to
/// reach an arbitrary address. It covers the case a CMS needs a plugin to cover,
/// a visitor reaching the site owner, and it is useless as a relay.
///
/// Delivery uses the site's own SMTP transport, `from` address and circuit
/// breaker. A plugin cannot configure its own.
///
/// Requires `"mail"` in the plugin's `[capabilities] host_interfaces`.
///
/// # Errors
///
/// Returns a negative host error code (see [`crate::host_errors`]): the
/// `ERR_MAIL_*` family covers an unconfigured SMTP host, an unconfigured site
/// contact address, a malformed request (an empty subject or body, a control
/// character in the subject, an unusable attachment) and a delivery failure.
#[cfg(target_arch = "wasm32")]
pub fn mail_send_to_site_contacts(
    subject: &str,
    body: &str,
    attachments: &[crate::types::MailAttachment],
) -> Result<(), i32> {
    let request_json = mail_request_json(subject, body, attachments, None)?;
    let result = unsafe {
        __mail_send_to_site_contacts(request_json.as_ptr() as i32, request_json.len() as i32)
    };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Send to the site contact address (stub for native testing, always succeeds).
///
/// Still builds the request, so a plugin's own tests exercise the encoding path
/// rather than skipping it.
#[cfg(not(target_arch = "wasm32"))]
pub fn mail_send_to_site_contacts(
    subject: &str,
    body: &str,
    attachments: &[crate::types::MailAttachment],
) -> Result<(), i32> {
    mail_request_json(subject, body, attachments, None).map(|_| ())
}

/// Send a message to the site's configured contact address, as
/// [`mail_send_to_site_contacts`] does, with replies going to `reply_to`: the
/// visitor who wrote, so the site owner's Reply reaches them.
///
/// `reply_to` becomes the message's `Reply-To` header and nothing else: the
/// kernel never sends to it, and the recipient is still the site's own
/// address. It must be exactly one plain mailbox (`name@example.com`, no
/// display name, no list, no control character).
///
/// Requires `"mail"` in the plugin's `[capabilities] host_interfaces`. Added in
/// 0.108.0; the existing function is unchanged.
///
/// # Errors
///
/// As [`mail_send_to_site_contacts`], and `ERR_MAIL_INVALID_REQUEST` when
/// `reply_to` is not one plain mailbox.
#[cfg(target_arch = "wasm32")]
pub fn mail_send_to_site_contacts_with_reply_to(
    subject: &str,
    body: &str,
    attachments: &[crate::types::MailAttachment],
    reply_to: &str,
) -> Result<(), i32> {
    let request_json = mail_request_json(subject, body, attachments, Some(reply_to))?;
    let result = unsafe {
        __mail_send_to_site_contacts(request_json.as_ptr() as i32, request_json.len() as i32)
    };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Send to the site contact address with a reply address (stub for native
/// testing, always succeeds). Still builds the request.
#[cfg(not(target_arch = "wasm32"))]
pub fn mail_send_to_site_contacts_with_reply_to(
    subject: &str,
    body: &str,
    attachments: &[crate::types::MailAttachment],
    reply_to: &str,
) -> Result<(), i32> {
    mail_request_json(subject, body, attachments, Some(reply_to)).map(|_| ())
}

/// The member mail request as it crosses the boundary.
#[derive(serde::Serialize)]
struct UserMailRequestWire<'a> {
    user_id: &'a str,
    subject: &'a str,
    body: &'a str,
}

/// Send a plain text message to one of the site's own members, by user id.
///
/// **The address is not a parameter, and never comes back.** The kernel
/// resolves it from the user id and the plugin never sees it. The kernel adds a
/// footer and `List-Unsubscribe` headers with a link that opts this user out
/// of this plugin's mail. Needs `mail` in `host_interfaces` **and**
/// `mail_users = true` under `[capabilities]`.
///
/// Each call is one synchronous send. To mail more than a handful of members,
/// enqueue one job per recipient and send from `tap_queue_worker`.
///
/// # Errors
///
/// [`ERR_MAIL_USERS_DENIED`](crate::host_errors::ERR_MAIL_USERS_DENIED) without
/// the capability,
/// [`ERR_MAIL_RATE_LIMITED`](crate::host_errors::ERR_MAIL_RATE_LIMITED) past the
/// plugin's or the recipient's bucket,
/// [`ERR_MAIL_RECIPIENT_UNAVAILABLE`](crate::host_errors::ERR_MAIL_RECIPIENT_UNAVAILABLE)
/// for an unknown, blocked or addressless user,
/// [`ERR_MAIL_OPTED_OUT`](crate::host_errors::ERR_MAIL_OPTED_OUT) when the user
/// unsubscribed from this plugin, and the codes `mail_send_to_site_contacts`
/// returns for a malformed message, no SMTP host, or a failed delivery.
#[cfg(target_arch = "wasm32")]
pub fn mail_send_to_user(user_id: &str, subject: &str, body: &str) -> Result<(), i32> {
    let request_json = serde_json::to_string(&UserMailRequestWire {
        user_id,
        subject,
        body,
    })
    .map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result =
        unsafe { __mail_send_to_user(request_json.as_ptr() as i32, request_json.len() as i32) };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Send to a member (stub for native testing, always succeeds).
///
/// Still builds the request, so a plugin's own tests exercise the encoding.
#[cfg(not(target_arch = "wasm32"))]
pub fn mail_send_to_user(user_id: &str, subject: &str, body: &str) -> Result<(), i32> {
    serde_json::to_string(&UserMailRequestWire {
        user_id,
        subject,
        body,
    })
    .map(|_| ())
    .map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)
}

/// The address mail request as it crosses the boundary.
#[derive(serde::Serialize)]
struct AddressMailRequestWire<'a> {
    address: &'a str,
    subject: &'a str,
    body: &'a str,
}

/// Send a plain text message to one email address the plugin supplies.
///
/// Needs `mail` in `host_interfaces`, `mail_addresses = true` under
/// `[capabilities]` **and** the operator naming the plugin in
/// `PLUGIN_MAIL_ADDRESS_ALLOW`. The kernel adds a footer saying why the reader
/// got the message. No attachments. Bounded per plugin and per recipient.
///
/// # Errors
///
/// [`ERR_MAIL_ADDRESS_DENIED`](crate::host_errors::ERR_MAIL_ADDRESS_DENIED)
/// without both grants,
/// [`ERR_MAIL_ADDRESS_INVALID`](crate::host_errors::ERR_MAIL_ADDRESS_INVALID)
/// when the address is not exactly one plain mailbox,
/// [`ERR_MAIL_RATE_LIMITED`](crate::host_errors::ERR_MAIL_RATE_LIMITED) past
/// either bucket, and the codes `mail_send_to_site_contacts` returns for a
/// malformed message, no SMTP host, or a failed delivery.
#[cfg(target_arch = "wasm32")]
pub fn mail_send_to_address(address: &str, subject: &str, body: &str) -> Result<(), i32> {
    let request_json = serde_json::to_string(&AddressMailRequestWire {
        address,
        subject,
        body,
    })
    .map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result =
        unsafe { __mail_send_to_address(request_json.as_ptr() as i32, request_json.len() as i32) };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Send to an address (stub for native testing, always succeeds).
///
/// Still builds the request, so a plugin's own tests exercise the encoding.
#[cfg(not(target_arch = "wasm32"))]
pub fn mail_send_to_address(address: &str, subject: &str, body: &str) -> Result<(), i32> {
    serde_json::to_string(&AddressMailRequestWire {
        address,
        subject,
        body,
    })
    .map(|_| ())
    .map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)
}

/// Base64-encode bytes with the standard alphabet and padding (RFC 4648 §4).
///
/// Hand-written rather than pulled in as a dependency: the SDK is compiled into
/// every plugin's wasm and carries four dependencies on purpose, and this is the
/// only place any plugin needs base64. The encoder is 20 lines and pinned to the
/// RFC's own test vectors below.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(ALPHABET[(triple >> 18 & 0x3F) as usize] as char);
        out.push(ALPHABET[(triple >> 12 & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6 & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Compute the hex-encoded SHA-256 hash of `data` through the kernel.
///
/// Plugins use the kernel's crypto host functions instead of bundling
/// their own crypto libraries into WASM.
///
/// # Errors
///
/// Returns a negative host error code on failure.
#[cfg(target_arch = "wasm32")]
pub fn crypto_sha256(data: &str) -> Result<String, i32> {
    // SHA-256 hex is always 64 chars.
    let mut buf = vec![0u8; 64];
    let result = unsafe {
        __crypto_sha256(
            data.as_ptr() as i32,
            data.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        buf.truncate(result as usize);
        String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
    }
}

/// Compute the hex-encoded HMAC-SHA256 of `message` keyed by `key`.
///
/// # Errors
///
/// Returns a negative host error code on failure.
#[cfg(target_arch = "wasm32")]
pub fn crypto_hmac_sha256(key: &str, message: &str) -> Result<String, i32> {
    // HMAC-SHA256 hex is always 64 chars.
    let mut buf = vec![0u8; 64];
    let result = unsafe {
        __crypto_hmac_sha256(
            key.as_ptr() as i32,
            key.len() as i32,
            message.as_ptr() as i32,
            message.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        buf.truncate(result as usize);
        String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
    }
}

/// Get `len` cryptographically-secure random bytes, hex-encoded.
///
/// The kernel rejects `len` outside the range `1..=256`.
///
/// # Errors
///
/// Returns a negative host error code on failure (including out-of-range `len`).
#[cfg(target_arch = "wasm32")]
pub fn crypto_random_bytes(len: u32) -> Result<String, i32> {
    // Up to 256 bytes -> 512 hex chars.
    let mut buf = vec![0u8; 512];
    let result =
        unsafe { __crypto_random_bytes(len as i32, buf.as_mut_ptr() as i32, buf.len() as i32) };
    if result < 0 {
        Err(result)
    } else {
        buf.truncate(result as usize);
        String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
    }
}

/// Compare two byte strings in constant time (timing-attack safe).
///
/// Returns `true` if equal, `false` otherwise (including on host failure).
#[cfg(target_arch = "wasm32")]
pub fn crypto_constant_time_eq(a: &str, b: &str) -> bool {
    let result = unsafe {
        __crypto_constant_time_eq(
            a.as_ptr() as i32,
            a.len() as i32,
            b.as_ptr() as i32,
            b.len() as i32,
        )
    };
    result == 1
}

/// Sign a JWT with ES256, using a key the operator mapped to this plugin
/// (B273). The key material never crosses into WASM memory: `key_ref` names
/// the key as the operator mapped it for this plugin in the
/// `crypto_signing_keys` site config entry (see the plugin guide's "Signing
/// a JWT" section), never a raw environment variable or file path of the
/// plugin's own choosing.
///
/// `header` is the JWS header the plugin wants; the host sets `alg` to
/// `ES256` regardless of what `header` carries. `claims` serializes to the
/// JWT claim set. Returns the compact JWS (`header.claims.signature`).
///
/// # Errors
///
/// Returns a negative host error code: no key is mapped for this plugin
/// under `key_ref` — the same answer for a key mapped to a different plugin
/// ([`crate::host_errors::ERR_CRYPTO_KEY_UNMAPPED`]); the mapped key is not a
/// usable P-256 key ([`crate::host_errors::ERR_CRYPTO_KEY_INVALID`]); or
/// `claims` failed to serialize
/// ([`crate::host_errors::ERR_SDK_SERIALIZE`]).
#[cfg(target_arch = "wasm32")]
pub fn crypto_sign_jwt_es256<T: serde::Serialize>(
    key_ref: &str,
    header: &crate::types::JwtHeader,
    claims: &T,
) -> Result<String, i32> {
    let header_json =
        serde_json::to_string(header).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let claims_json =
        serde_json::to_string(claims).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __crypto_sign_jwt_es256(
            key_ref.as_ptr() as i32,
            key_ref.len() as i32,
            header_json.as_ptr() as i32,
            header_json.len() as i32,
            claims_json.as_ptr() as i32,
            claims_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    let len = result as usize;
    if len >= MAX_OUTPUT_BUFFER {
        return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
    }
    buf.truncate(len);
    String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
}

/// Compute a SHA-256 hash (stub for native testing, returns empty string).
#[cfg(not(target_arch = "wasm32"))]
pub fn crypto_sha256(_data: &str) -> Result<String, i32> {
    Ok(String::new())
}

/// Compute an HMAC-SHA256 (stub for native testing, returns empty string).
#[cfg(not(target_arch = "wasm32"))]
pub fn crypto_hmac_sha256(_key: &str, _message: &str) -> Result<String, i32> {
    Ok(String::new())
}

/// Get random bytes (stub for native testing, returns empty string).
#[cfg(not(target_arch = "wasm32"))]
pub fn crypto_random_bytes(_len: u32) -> Result<String, i32> {
    Ok(String::new())
}

/// Constant-time compare (stub for native testing; plain, non-constant-time equality).
#[cfg(not(target_arch = "wasm32"))]
pub fn crypto_constant_time_eq(a: &str, b: &str) -> bool {
    a == b
}

/// Sign a JWT with ES256 (stub for native testing, returns empty string).
#[cfg(not(target_arch = "wasm32"))]
pub fn crypto_sign_jwt_es256<T: serde::Serialize>(
    _key_ref: &str,
    _header: &crate::types::JwtHeader,
    _claims: &T,
) -> Result<String, i32> {
    Ok(String::new())
}

/// Get the current user's ID as a string.
///
/// Returns an empty string if no user is authenticated or the host
/// function fails.
#[cfg(target_arch = "wasm32")]
pub fn current_user_id() -> String {
    let mut buf = vec![0u8; 256];
    let result = unsafe { __current_user_id(buf.as_mut_ptr() as i32, buf.len() as i32) };
    if result <= 0 {
        return String::new();
    }
    buf.truncate(result as usize);
    String::from_utf8(buf).unwrap_or_default()
}

/// Get the current user's ID (stub for native testing, returns empty).
#[cfg(not(target_arch = "wasm32"))]
pub fn current_user_id() -> String {
    String::new()
}

/// Public facts about the site's users, by id: name, status, timezone,
/// language and when the account was created. Never an address.
///
/// Requires `user_directory = true` under `[capabilities]` as well as
/// `user-api` in `host_interfaces`. Ids that name no user are left out of the
/// answer. At most 100 ids a call, in one database query, so look a batch up
/// rather than one id at a time.
///
/// # Errors
///
/// [`ERR_USER_DIRECTORY_DENIED`](crate::host_errors::ERR_USER_DIRECTORY_DENIED)
/// without the capability,
/// [`ERR_USER_IDS_INVALID`](crate::host_errors::ERR_USER_IDS_INVALID) for an id
/// that is not a user id,
/// [`ERR_USER_IDS_TOO_MANY`](crate::host_errors::ERR_USER_IDS_TOO_MANY) for more
/// than 100, and the standard negative codes for a failed read.
#[cfg(target_arch = "wasm32")]
pub fn load_users(user_ids: &[&str]) -> Result<Vec<crate::types::UserSummary>, i32> {
    let ids_json =
        serde_json::to_string(user_ids).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __load_users(
            ids_json.as_ptr() as i32,
            ids_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Look users up by id (stub for native testing; there is no directory to
/// ask, so no user is found).
#[cfg(not(target_arch = "wasm32"))]
pub fn load_users(_user_ids: &[&str]) -> Result<Vec<crate::types::UserSummary>, i32> {
    Ok(Vec::new())
}

/// The one account named `name`: the same public facts [`load_users`]
/// answers, or `None` when no account has that name.
///
/// Matches case-insensitively, the same way the kernel's own login matches a
/// name. Requires `user_directory = true` under `[capabilities]`, the same
/// grant `load_users` needs. No status or identity filter beyond that grant:
/// a blocked account or the anonymous account answers like any other.
///
/// # Errors
///
/// [`ERR_USER_DIRECTORY_DENIED`](crate::host_errors::ERR_USER_DIRECTORY_DENIED)
/// without the capability,
/// [`ERR_USER_NAME_INVALID`](crate::host_errors::ERR_USER_NAME_INVALID) when
/// `name` is empty or longer than 255 characters, and the standard negative
/// codes for a failed read.
#[cfg(target_arch = "wasm32")]
pub fn find_user_by_name(name: &str) -> Result<Option<crate::types::UserSummary>, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __find_user_by_name(
            name.as_ptr() as i32,
            name.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Look a user up by name (stub for native testing; there is no directory to
/// ask, so no user is found).
#[cfg(not(target_arch = "wasm32"))]
pub fn find_user_by_name(_name: &str) -> Result<Option<crate::types::UserSummary>, i32> {
    Ok(None)
}

/// Up to 10 accounts whose name starts with `prefix`, sorted by name: a short
/// list an autocomplete widget can offer as a person types.
///
/// Matches case-insensitively. Requires `user_directory = true` under
/// `[capabilities]`, the same grant [`load_users`] needs, and the same
/// visibility rule as [`find_user_by_name`] applies.
///
/// # Errors
///
/// [`ERR_USER_DIRECTORY_DENIED`](crate::host_errors::ERR_USER_DIRECTORY_DENIED)
/// without the capability,
/// [`ERR_USER_NAME_PREFIX_INVALID`](crate::host_errors::ERR_USER_NAME_PREFIX_INVALID)
/// when `prefix` is empty or longer than 255 characters, and the standard
/// negative codes for a failed read.
#[cfg(target_arch = "wasm32")]
pub fn find_users_by_name_prefix(prefix: &str) -> Result<Vec<crate::types::UserSummary>, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __find_users_by_name_prefix(
            prefix.as_ptr() as i32,
            prefix.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Look users up by name prefix (stub for native testing; there is no
/// directory to ask, so no user is found).
#[cfg(not(target_arch = "wasm32"))]
pub fn find_users_by_name_prefix(_prefix: &str) -> Result<Vec<crate::types::UserSummary>, i32> {
    Ok(Vec::new())
}

/// Filter `text` through the text format `format`, exactly as the kernel does
/// when it renders a field in that format.
///
/// A plugin that renders HTML a user wrote must pass it through this before
/// returning it: the kernel does not filter a plugin's output for it. The
/// format must be one the user the plugin is acting for may use
/// (`plain_text` always; `filtered_html` with `use filtered_html`;
/// `full_html` with `use full_html`). Declare `text-format` in
/// `host_interfaces`.
///
/// # Errors
///
/// [`ERR_TEXT_FORMAT_NOT_PERMITTED`](crate::host_errors::ERR_TEXT_FORMAT_NOT_PERMITTED)
/// when the user may not use the format,
/// [`ERR_TEXT_FORMAT_UNKNOWN`](crate::host_errors::ERR_TEXT_FORMAT_UNKNOWN) for a
/// format that does not exist,
/// [`ERR_TEXT_FORMAT_TOO_LARGE`](crate::host_errors::ERR_TEXT_FORMAT_TOO_LARGE)
/// when the result is larger than the output buffer, and the standard
/// negative codes for a failed read.
#[cfg(target_arch = "wasm32")]
pub fn filter_text(text: &str, format: &str) -> Result<String, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __filter_text(
            text.as_ptr() as i32,
            text.len() as i32,
            format.as_ptr() as i32,
            format.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
}

/// Convert a stored file to Markdown.
///
/// `file_id` is a `file_managed` id, `options_json` is `{max_pages?,
/// max_input_bytes?, save_images?}` or an empty string. Returns the JSON
/// `{markdown, images, report}`: the images are file ids, saved as permanent
/// files of the source file's owner, and the Markdown points at them. Declare
/// `doc-convert` in `host_interfaces`; from cron or the queue worker also
/// declare `item_background`.
///
/// # Errors
///
/// [`ERR_DOC_NOT_FOUND`](crate::host_errors::ERR_DOC_NOT_FOUND),
/// [`ERR_DOC_TOO_LARGE`](crate::host_errors::ERR_DOC_TOO_LARGE),
/// [`ERR_DOC_NEEDS_OCR`](crate::host_errors::ERR_DOC_NEEDS_OCR),
/// [`ERR_DOC_MALFORMED`](crate::host_errors::ERR_DOC_MALFORMED),
/// [`ERR_DOC_UNSUPPORTED`](crate::host_errors::ERR_DOC_UNSUPPORTED),
/// [`ERR_DOC_TIMED_OUT`](crate::host_errors::ERR_DOC_TIMED_OUT) and
/// [`ERR_DOC_DENIED`](crate::host_errors::ERR_DOC_DENIED), named by
/// [`doc_convert_error_name`] as the contract's short codes.
#[cfg(target_arch = "wasm32")]
pub fn convert_file(file_id: &str, options_json: &str) -> Result<String, i32> {
    let mut buf = vec![0u8; 16 * 1024 * 1024];
    let result = unsafe {
        __doc_convert_file(
            file_id.as_ptr() as i32,
            file_id.len() as i32,
            options_json.as_ptr() as i32,
            options_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
}

/// Convert a stored file to Markdown (stub for native testing: there is no
/// kernel to ask, so every file is `ERR_DOC_NOT_FOUND`).
#[cfg(not(target_arch = "wasm32"))]
pub fn convert_file(_file_id: &str, _options_json: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_DOC_NOT_FOUND)
}

/// The contract's short name for a [`convert_file`] error code (`not-found`,
/// `too-large`, `needs-ocr`, `malformed`, `unsupported`, `timed-out`,
/// `denied`), `None` for any other code.
pub fn doc_convert_error_name(code: i32) -> Option<&'static str> {
    use crate::host_errors::*;
    match code {
        ERR_DOC_NOT_FOUND => Some("not-found"),
        ERR_DOC_TOO_LARGE => Some("too-large"),
        ERR_DOC_NEEDS_OCR => Some("needs-ocr"),
        ERR_DOC_MALFORMED => Some("malformed"),
        ERR_DOC_UNSUPPORTED => Some("unsupported"),
        ERR_DOC_TIMED_OUT => Some("timed-out"),
        ERR_DOC_DENIED => Some("denied"),
        _ => None,
    }
}

/// Turn an address into coordinates through the site's `geo.geocode` slot.
///
/// The kernel validates the request, answers from its cache when it can, and
/// otherwise asks the providers the operator chose, one at a time and never
/// faster than each one's declared interval. **A failure to geocode is an
/// answer, not an error**: a provider that is down, an address nobody knows and
/// a site with only the built in provider all come back as `Ok` with
/// [`GeocodeResponse::NotFound`], `Temporary`, `Permanent` or `Unavailable`, so a
/// save can carry on without a point. Declare `geo` in `host_interfaces`.
///
/// The address leaves the site for the vendor the operator chose; see
/// `docs/design/slots.md`.
///
/// # Errors
///
/// A host error code, for a failure of the call itself:
/// [`ERR_NO_SERVICES`](crate::host_errors::ERR_NO_SERVICES) when the kernel has
/// no geocoding service, [`ERR_SDK_SERIALIZE`](crate::host_errors::ERR_SDK_SERIALIZE)
/// and [`ERR_SDK_DESERIALIZE`](crate::host_errors::ERR_SDK_DESERIALIZE) for the
/// wire.
#[cfg(target_arch = "wasm32")]
pub fn geocode(
    request: &crate::types::GeocodeRequest,
) -> Result<crate::types::GeocodeResponse, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; 16 * 1024];
    let result = unsafe {
        __geo_geocode(
            json.as_ptr() as i32,
            json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Geocode an address (stub for native testing): always `Unavailable`.
#[cfg(not(target_arch = "wasm32"))]
pub fn geocode(
    _request: &crate::types::GeocodeRequest,
) -> Result<crate::types::GeocodeResponse, i32> {
    Ok(crate::types::GeocodeResponse::Unavailable)
}

/// Queue a text message to one recipient (B318). Needs `message` in
/// `[capabilities] host_interfaces`.
///
/// `to` must normalise to E.164 (a leading `+` or `00`, then 7 to 15 digits)
/// and `body` is plain text of at most 1600 characters. Success returns the
/// message id: the message is queued, sent by the site's `message.send`
/// provider with retries; it does not mean delivered. Refusals, each with its
/// own code, mean nothing was queued: `ERR_MESSAGE_NOT_CONFIGURED`,
/// `ERR_MESSAGE_INVALID_RECIPIENT`, `ERR_MESSAGE_INVALID_BODY`,
/// `ERR_MESSAGE_DAILY_LIMIT` and `ERR_MESSAGE_RECIPIENT_LIMIT`. SMS costs real
/// money: do not retry a refusal in a loop.
#[cfg(target_arch = "wasm32")]
pub fn message_send(to: &str, body: &str) -> Result<String, i32> {
    let mut buf = vec![0u8; 256];
    let result = unsafe {
        __message_send(
            to.as_ptr() as i32,
            to.len() as i32,
            body.as_ptr() as i32,
            body.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
}

/// Whether the acting user is an active member of the group (B298c). Needs
/// the `group-api` host interface.
#[cfg(target_arch = "wasm32")]
pub fn group_is_member(group_id: &str) -> Result<bool, i32> {
    let r = unsafe { __group_is_member(group_id.as_ptr() as i32, group_id.len() as i32) };
    if r < 0 { Err(r) } else { Ok(r == 1) }
}

/// Whether the acting user holds the group permission in the group (B298c).
#[cfg(target_arch = "wasm32")]
pub fn group_has_permission(group_id: &str, permission: &str) -> Result<bool, i32> {
    let r = unsafe {
        __group_has_permission(
            group_id.as_ptr() as i32,
            group_id.len() as i32,
            permission.as_ptr() as i32,
            permission.len() as i32,
        )
    };
    if r < 0 { Err(r) } else { Ok(r == 1) }
}

/// Whether the groups an item is in, or the group it is, let the acting user
/// `"view"`, `"update"` or `"delete"` it, by their rules alone: `true` where
/// none governs the operation, `false` for an item that is not there. Needs the
/// `group-api` host interface.
///
/// It asks no plugin, so a `tap_item_access` handler may call it, where every
/// `item-api` call is refused: one that grants an edit by its own rule asks
/// first whether the user may see the item at all.
#[cfg(target_arch = "wasm32")]
pub fn group_allows(item_id: &str, operation: &str) -> Result<bool, i32> {
    let r = unsafe {
        __group_allows(
            item_id.as_ptr() as i32,
            item_id.len() as i32,
            operation.as_ptr() as i32,
            operation.len() as i32,
        )
    };
    if r < 0 { Err(r) } else { Ok(r == 1) }
}

#[cfg(target_arch = "wasm32")]
fn group_out(call: impl FnOnce(i32, i32) -> i32) -> Result<String, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = call(buf.as_mut_ptr() as i32, buf.len() as i32);
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
}

/// The acting user's individual roles in the group, as a JSON array (B298c).
#[cfg(target_arch = "wasm32")]
pub fn group_member_roles(group_id: &str) -> Result<String, i32> {
    group_out(|o, m| unsafe {
        __group_member_roles(group_id.as_ptr() as i32, group_id.len() as i32, o, m)
    })
}

/// The acting user's groups, paged, as `{"total", "groups": [...]}` (B298c).
#[cfg(target_arch = "wasm32")]
pub fn group_my_groups(offset: u32, limit: u32) -> Result<String, i32> {
    group_out(|o, m| unsafe { __group_my_groups(offset as i32, limit as i32, o, m) })
}

/// A group's members, paged, as `{"total", "members": [...]}` (B298c).
#[cfg(target_arch = "wasm32")]
pub fn group_members(group_id: &str, offset: u32, limit: u32) -> Result<String, i32> {
    group_out(|o, m| unsafe {
        __group_members(
            group_id.as_ptr() as i32,
            group_id.len() as i32,
            offset as i32,
            limit as i32,
            o,
            m,
        )
    })
}

/// Add a relationship as the acting user: `{"kind": "member" | "content",
/// "target_id": uuid, "roles"?: [...]}`. Returns `{"action": ...}` (B298c).
#[cfg(target_arch = "wasm32")]
pub fn group_add_relationship(group_id: &str, request_json: &str) -> Result<String, i32> {
    group_out(|o, m| unsafe {
        __group_add_relationship(
            group_id.as_ptr() as i32,
            group_id.len() as i32,
            request_json.as_ptr() as i32,
            request_json.len() as i32,
            o,
            m,
        )
    })
}

/// Remove a relationship as the acting user. Whether there was one (B298c).
#[cfg(target_arch = "wasm32")]
pub fn group_remove_relationship(group_id: &str, request_json: &str) -> Result<bool, i32> {
    let r = unsafe {
        __group_remove_relationship(
            group_id.as_ptr() as i32,
            group_id.len() as i32,
            request_json.as_ptr() as i32,
            request_json.len() as i32,
        )
    };
    if r < 0 { Err(r) } else { Ok(r == 1) }
}

/// Native stubs for the group calls: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_is_member(_group_id: &str) -> Result<bool, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_has_permission(_group_id: &str, _permission: &str) -> Result<bool, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_allows(_item_id: &str, _operation: &str) -> Result<bool, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_member_roles(_group_id: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_my_groups(_offset: u32, _limit: u32) -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_members(_group_id: &str, _offset: u32, _limit: u32) -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_add_relationship(_group_id: &str, _request_json: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_remove_relationship(_group_id: &str, _request_json: &str) -> Result<bool, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/group-api")]
unsafe extern "C" {
    #[link_name = "group-types"]
    fn __group_types(out_ptr: i32, out_max: i32) -> i32;
    #[link_name = "save-group-type"]
    fn __save_group_type(t_ptr: i32, t_len: i32) -> i32;
}

/// Every group type's config as a JSON array, for a user holding `administer
/// group types` (B298c). On a site's own host, the site's own types only, for
/// a user holding `administer site group types`.
#[cfg(target_arch = "wasm32")]
pub fn group_types() -> Result<String, i32> {
    group_out(|o, m| unsafe { __group_types(o, m) })
}

/// Save one group type's config, for a user holding `administer group types`
/// (B298c). On a site's own host it is saved as the site's own, for a user
/// holding `administer site group types`; a name a network type, or for a new
/// type a network item type, already uses is refused with
/// [`host_errors::ERR_GROUP_CONFLICT`](crate::host_errors::ERR_GROUP_CONFLICT).
#[cfg(target_arch = "wasm32")]
pub fn save_group_type(type_json: &str) -> Result<(), i32> {
    let r = unsafe { __save_group_type(type_json.as_ptr() as i32, type_json.len() as i32) };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_types() -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}
/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_group_type(_type_json: &str) -> Result<(), i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/group-api")]
unsafe extern "C" {
    #[link_name = "group-info"]
    fn __group_info(g_ptr: i32, g_len: i32, out_ptr: i32, out_max: i32) -> i32;
}

/// What a group page needs about one group as the acting user: the group, its
/// join policy, the user's standing and what they may do (B298c). Refused with
/// `ERR_GROUP_DENIED` for a user who may not view the group.
#[cfg(target_arch = "wasm32")]
pub fn group_info(group_id: &str) -> Result<String, i32> {
    group_out(|o, m| unsafe { __group_info(group_id.as_ptr() as i32, group_id.len() as i32, o, m) })
}

/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_info(_group_id: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/group-api")]
unsafe extern "C" {
    #[link_name = "group-directory"]
    fn __group_directory(t_ptr: i32, t_len: i32, out_ptr: i32, out_max: i32) -> i32;
}

/// The group directory as the acting user sees it on the current site
/// (BG118): a JSON array of the group types the site sees, by label, each
/// `{"machine_name", "label", "join_policy", "visibility", "groups"}`.
/// `groups` is filled for the type named `type_name`, or for every type when
/// it is empty, and is empty for the others, so a name of no type gives the
/// types alone. A type's groups are those the user may view among its first
/// 100 published groups, each `{"group_id", "title", "member_count",
/// "content_count"}`. A reply larger than the buffer is
/// [`ERR_SDK_OUTPUT_BUFFER_EXCEEDED`](crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED),
/// never cut short, so a caller whose whole directory overflows asks again a
/// type at a time; a background principal gets
/// [`ERR_GROUP_DENIED`](crate::host_errors::ERR_GROUP_DENIED).
#[cfg(target_arch = "wasm32")]
pub fn group_directory(type_name: &str) -> Result<String, i32> {
    group_out(|o, m| unsafe {
        __group_directory(type_name.as_ptr() as i32, type_name.len() as i32, o, m)
    })
}

/// Native stub: there is no kernel.
#[cfg(not(target_arch = "wasm32"))]
pub fn group_directory(_type_name: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

/// Cast or change the acting user's vote. Needs the `vote` host interface.
///
/// Refused with [`ERR_VOTE_NOT_FOUND`](crate::host_errors::ERR_VOTE_NOT_FOUND),
/// [`ERR_VOTE_DENIED`](crate::host_errors::ERR_VOTE_DENIED),
/// [`ERR_VOTE_INVALID`](crate::host_errors::ERR_VOTE_INVALID) or
/// [`ERR_VOTE_RATE_LIMITED`](crate::host_errors::ERR_VOTE_RATE_LIMITED).
#[cfg(target_arch = "wasm32")]
pub fn cast_vote(request: &crate::types::VoteRequest) -> Result<crate::types::VoteAnswer, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __vote_cast(
            json.as_ptr() as i32,
            json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Retract the acting user's vote; the request's ballot is not read. Needs the
/// `vote` host interface. Refused as [`cast_vote`] is.
#[cfg(target_arch = "wasm32")]
pub fn retract_vote(request: &crate::types::VoteRequest) -> Result<crate::types::VoteAnswer, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __vote_retract(
            json.as_ptr() as i32,
            json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Create a vocabulary owned by one owner of a type this plugin declares
/// under `[[vocabulary_owners]]` (B108). Needs the `vocabulary` host
/// interface.
///
/// Returns the vocabulary, or
/// [`ERR_VOCABULARY_OWNER_UNDECLARED`](crate::host_errors::ERR_VOCABULARY_OWNER_UNDECLARED),
/// [`ERR_VOCABULARY_INVALID`](crate::host_errors::ERR_VOCABULARY_INVALID) or
/// [`ERR_VOCABULARY_EXISTS`](crate::host_errors::ERR_VOCABULARY_EXISTS).
#[cfg(target_arch = "wasm32")]
pub fn create_owned_vocabulary(
    request: &crate::types::OwnedVocabularyRequest,
) -> Result<crate::types::Vocabulary, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __create_owned_vocabulary(
            json.as_ptr() as i32,
            json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// The vocabularies one owner owns, for an owner type this plugin declares
/// (B108). Needs the `vocabulary` host interface.
#[cfg(target_arch = "wasm32")]
pub fn list_owned_vocabularies(
    owner_type: &str,
    owner_id: &str,
) -> Result<Vec<crate::types::Vocabulary>, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __list_owned_vocabularies(
            owner_type.as_ptr() as i32,
            owner_type.len() as i32,
            owner_id.as_ptr() as i32,
            owner_id.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// The tags of one vocabulary with the ids, slugs or labels `request` names,
/// by label. Needs the `vocabulary` host interface.
///
/// It reaches the site's own vocabularies and those of the owners this plugin
/// declares: any other owner's is
/// [`ERR_VOCABULARY_OWNER_UNDECLARED`](crate::host_errors::ERR_VOCABULARY_OWNER_UNDECLARED),
/// none at all
/// [`ERR_VOCABULARY_NOT_FOUND`](crate::host_errors::ERR_VOCABULARY_NOT_FOUND).
#[cfg(target_arch = "wasm32")]
pub fn find_tags(request: &crate::types::FindTagsRequest) -> Result<Vec<crate::types::Tag>, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __find_tags(
            json.as_ptr() as i32,
            json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Add a tag to a vocabulary, as the acting user, or find the one it has under
/// this label. Needs the `vocabulary` host interface.
///
/// The user needs what the add-term screen needs, else
/// [`ERR_VOCABULARY_DENIED`](crate::host_errors::ERR_VOCABULARY_DENIED); a slug
/// another tag has is
/// [`ERR_VOCABULARY_TAG_EXISTS`](crate::host_errors::ERR_VOCABULARY_TAG_EXISTS).
#[cfg(target_arch = "wasm32")]
pub fn add_tag(request: &crate::types::AddTagRequest) -> Result<crate::types::AddedTag, i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __add_tag(
            json.as_ptr() as i32,
            json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Set one of this plugin's precise timers (B278), replacing any of the same
/// name. Needs the `timer` host interface. When it is due the kernel calls
/// this plugin's `tap_timer`, once across every server.
///
/// Refused with
/// [`ERR_TIMER_INVALID`](crate::host_errors::ERR_TIMER_INVALID),
/// [`ERR_TIMER_PAYLOAD_TOO_LARGE`](crate::host_errors::ERR_TIMER_PAYLOAD_TOO_LARGE),
/// [`ERR_TIMER_REPEAT_TOO_SHORT`](crate::host_errors::ERR_TIMER_REPEAT_TOO_SHORT) or
/// [`ERR_TIMER_LIMIT`](crate::host_errors::ERR_TIMER_LIMIT).
#[cfg(target_arch = "wasm32")]
pub fn timer_set(request: &crate::types::TimerRequest) -> Result<(), i32> {
    let json = serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let result = unsafe { __timer_set(json.as_ptr() as i32, json.len() as i32) };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Cancel one of this plugin's timers (B278). Returns whether it had one of
/// that name. Needs the `timer` host interface.
#[cfg(target_arch = "wasm32")]
pub fn timer_cancel(name: &str) -> Result<bool, i32> {
    let result = unsafe { __timer_cancel(name.as_ptr() as i32, name.len() as i32) };
    if result < 0 {
        Err(result)
    } else {
        Ok(result == 1)
    }
}

/// One of this plugin's timers (B278), or `None`. Needs the `timer` host
/// interface; another plugin's timers are never visible.
#[cfg(target_arch = "wasm32")]
pub fn timer_get(name: &str) -> Result<Option<crate::types::TimerInfo>, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __timer_get(
            name.as_ptr() as i32,
            name.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        return Err(result);
    }
    if result == 0 {
        return Ok(None);
    }
    buf.truncate(result as usize);
    serde_json::from_slice(&buf)
        .map(Some)
        .map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
}

/// Check if the current user has a specific permission.
///
/// Returns `true` if the user has the permission, `false` otherwise
/// (including on host function failure).
#[cfg(target_arch = "wasm32")]
pub fn current_user_has_permission(permission: &str) -> bool {
    let result = unsafe {
        __current_user_has_permission(permission.as_ptr() as i32, permission.len() as i32)
    };
    result == 1
}

/// Check permission (stub for native testing, always returns true).
#[cfg(not(target_arch = "wasm32"))]
pub fn current_user_has_permission(_permission: &str) -> bool {
    true
}

/// Get a site variable by name, with a default fallback.
///
/// Variables are persistent key-value configuration stored in the
/// database. Returns the default value if the variable is not set.
///
/// # Errors
///
/// Returns a negative error code on host function failure.
#[cfg(target_arch = "wasm32")]
pub fn variables_get(name: &str, default: &str) -> Result<String, i32> {
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __variables_get(
            name.as_ptr() as i32,
            name.len() as i32,
            default.as_ptr() as i32,
            default.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        let len = result as usize;
        if len >= MAX_OUTPUT_BUFFER {
            return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
        }
        buf.truncate(len);
        String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)
    }
}

/// Get a site variable (stub for native testing, returns default).
#[cfg(not(target_arch = "wasm32"))]
pub fn variables_get(_name: &str, default: &str) -> Result<String, i32> {
    Ok(default.to_string())
}

/// Set a site variable.
///
/// # Errors
///
/// Returns a negative error code on failure, 0 on success.
#[cfg(target_arch = "wasm32")]
pub fn variables_set(name: &str, value: &str) -> Result<(), i32> {
    let result = unsafe {
        __variables_set(
            name.as_ptr() as i32,
            name.len() as i32,
            value.as_ptr() as i32,
            value.len() as i32,
        )
    };
    if result < 0 { Err(result) } else { Ok(()) }
}

/// Set a site variable (stub for native testing, always succeeds).
#[cfg(not(target_arch = "wasm32"))]
pub fn variables_set(_name: &str, _value: &str) -> Result<(), i32> {
    Ok(())
}

/// Log a message through the kernel's tracing system.
///
/// Valid levels: `"trace"`, `"debug"`, `"info"`, `"warn"`, `"error"`.
///
/// The line carries the name the kernel knows the plugin by; `plugin_name` is
/// ignored. A message is one line, cut at 8 KB.
#[cfg(target_arch = "wasm32")]
pub fn log(level: &str, plugin_name: &str, message: &str) {
    unsafe {
        __log(
            level.as_ptr() as i32,
            level.len() as i32,
            plugin_name.as_ptr() as i32,
            plugin_name.len() as i32,
            message.as_ptr() as i32,
            message.len() as i32,
        );
    }
}

/// Log a message (stub for native testing, prints to stderr).
#[cfg(not(target_arch = "wasm32"))]
pub fn log(level: &str, plugin_name: &str, message: &str) {
    eprintln!("[{level}] {plugin_name}: {message}");
}

/// Make an AI request through the kernel's provider registry.
///
/// The kernel resolves the provider, injects the API key, makes the HTTP
/// request, and returns a normalized response. API keys never cross the
/// WASM boundary.
///
/// # Errors
///
/// Returns the host error code (negative i32) on failure. See
/// [`crate::host_errors`] for AI-specific error codes.
#[cfg(target_arch = "wasm32")]
pub fn ai_request(request: &crate::types::AiRequest) -> Result<crate::types::AiResponse, i32> {
    let request_json =
        serde_json::to_string(request).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    let mut buf = vec![0u8; MAX_OUTPUT_BUFFER];
    let result = unsafe {
        __ai_request(
            request_json.as_ptr() as i32,
            request_json.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        let len = result as usize;
        if len >= MAX_OUTPUT_BUFFER {
            return Err(crate::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED);
        }
        buf.truncate(len);
        let json = String::from_utf8(buf).map_err(|_| crate::host_errors::ERR_SDK_UTF8)?;
        serde_json::from_str(&json).map_err(|_| crate::host_errors::ERR_SDK_DESERIALIZE)
    }
}

/// Invoke a published function on another plugin (FR-4a plugin-to-plugin call).
///
/// The kernel routes the call to `plugin`'s `function` export, passing `payload`
/// (an opaque UTF-8 JSON string the caller and callee agree on) and returning the
/// target function's JSON result.
///
/// To call another plugin at all, this plugin must declare
/// `host_interfaces = ["plugin-api"]`; the target must list `function` in its own
/// `[capabilities].public_functions` (deny-by-default).
///
/// # Errors
///
/// Returns an error string beginning with a frozen kebab prefix:
/// `target-not-found`, `permission-denied`, `function-not-exported`,
/// `target-errored`, or `payload-too-large` (payload/result over 1 MiB). Branch
/// on the prefix; the suffix is informational human detail.
#[cfg(target_arch = "wasm32")]
pub fn invoke(plugin: &str, function: &str, payload: &str) -> Result<String, String> {
    let mut buf = vec![0u8; INVOKE_MAX_BUFFER];
    let r = unsafe {
        __plugin_invoke(
            plugin.as_ptr() as i32,
            plugin.len() as i32,
            function.as_ptr() as i32,
            function.len() as i32,
            payload.as_ptr() as i32,
            payload.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    // ABI: r >= 0 ⇒ Ok, out[0..r]; r < 0 ⇒ Err, out[0..(-r - 1)] (see kernel
    // host/plugin_api.rs module ABI note).
    if r >= 0 {
        buf.truncate(r as usize);
        String::from_utf8(buf).map_err(|_| "target-errored: invalid UTF-8 result".to_string())
    } else {
        let n = ((-r) - 1) as usize;
        buf.truncate(n.min(INVOKE_MAX_BUFFER));
        Err(String::from_utf8(buf)
            .unwrap_or_else(|_| "target-errored: invalid UTF-8 error".to_string()))
    }
}

/// Check whether another plugin is installed, enabled, and exposes ≥1 publicly
/// invocable function (i.e. whether [`invoke`] could reach it).
///
/// This is invocability-aware, not a plain installed-check: a plugin that is
/// installed but publishes no functions returns `false`.
#[cfg(target_arch = "wasm32")]
pub fn plugin_exists(plugin: &str) -> bool {
    let r = unsafe { __plugin_exists(plugin.as_ptr() as i32, plugin.len() as i32) };
    r == 1
}

/// The plugin whose [`invoke`] started the function now running: the direct
/// caller, not the first plugin of a chain. `None` in a tap the kernel
/// dispatched. The kernel sets it, so a plugin can rely on it, for example to
/// refuse a function to every caller but the one it trusts. Needs
/// `host_interfaces = ["plugin-api"]`.
#[cfg(target_arch = "wasm32")]
pub fn invoke_caller() -> Option<String> {
    let mut buf = vec![0u8; 256];
    let n = unsafe { __plugin_caller(buf.as_mut_ptr() as i32, buf.len() as i32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

// --------------------------------------------------------------------------
// Native stubs for testing — no actual DB access
// --------------------------------------------------------------------------

/// Invoke a function on another plugin (stub for native testing).
///
/// Native builds have no kernel host, so this always reports the target as
/// unresolvable.
#[cfg(not(target_arch = "wasm32"))]
pub fn invoke(_plugin: &str, _function: &str, _payload: &str) -> Result<String, String> {
    Err("target-not-found: invoke unavailable in native test stub".to_string())
}

/// Check whether another plugin is invocable (stub for native testing, always false).
#[cfg(not(target_arch = "wasm32"))]
pub fn plugin_exists(_plugin: &str) -> bool {
    false
}

/// The invoking plugin (stub for native testing, always `None`).
#[cfg(not(target_arch = "wasm32"))]
pub fn invoke_caller() -> Option<String> {
    None
}

/// Make an outbound HTTP request (stub for native testing, returns mock 200).
#[cfg(not(target_arch = "wasm32"))]
pub fn http_request(
    _request: &crate::types::HttpRequest,
) -> Result<crate::types::HttpResponse, i32> {
    Ok(crate::types::HttpResponse {
        status: 200,
        headers: std::collections::HashMap::new(),
        body: "[]".to_string(),
    })
}

/// Open a streaming HTTP fetch (stub for native testing, returns handle 0 with a
/// mock 200 and no headers).
#[cfg(not(target_arch = "wasm32"))]
pub fn http_open(
    _request: &crate::types::HttpRequest,
) -> Result<crate::types::HttpOpenResponse, i32> {
    Ok(crate::types::HttpOpenResponse::new(
        0,
        200,
        std::collections::HashMap::new(),
    ))
}

/// Read from a streaming handle (stub for native testing, returns EOF).
#[cfg(not(target_arch = "wasm32"))]
pub fn http_read(_handle: u32) -> Result<Vec<u8>, i32> {
    Ok(Vec::new())
}

/// Close a streaming handle (stub for native testing, always succeeds).
#[cfg(not(target_arch = "wasm32"))]
pub fn http_close(_handle: u32) -> Result<(), i32> {
    Ok(())
}

/// Cast a vote (stub for native testing): there is no kernel, so none is cast.
#[cfg(not(target_arch = "wasm32"))]
pub fn cast_vote(_request: &crate::types::VoteRequest) -> Result<crate::types::VoteAnswer, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

/// Retract a vote (stub for native testing): there is no kernel, so there is
/// none.
#[cfg(not(target_arch = "wasm32"))]
pub fn retract_vote(_request: &crate::types::VoteRequest) -> Result<crate::types::VoteAnswer, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

/// Create an owned vocabulary (stub for native testing): there is no
/// kernel, so nothing is created.
#[cfg(not(target_arch = "wasm32"))]
pub fn create_owned_vocabulary(
    _request: &crate::types::OwnedVocabularyRequest,
) -> Result<crate::types::Vocabulary, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

/// List an owner's vocabularies (stub for native testing): none.
#[cfg(not(target_arch = "wasm32"))]
pub fn list_owned_vocabularies(
    _owner_type: &str,
    _owner_id: &str,
) -> Result<Vec<crate::types::Vocabulary>, i32> {
    Ok(Vec::new())
}

/// Find tags (stub for native testing): none.
#[cfg(not(target_arch = "wasm32"))]
pub fn find_tags(_request: &crate::types::FindTagsRequest) -> Result<Vec<crate::types::Tag>, i32> {
    Ok(Vec::new())
}

/// Add a tag (stub for native testing): there is no kernel, so nothing is
/// added.
#[cfg(not(target_arch = "wasm32"))]
pub fn add_tag(_request: &crate::types::AddTagRequest) -> Result<crate::types::AddedTag, i32> {
    Err(crate::host_errors::ERR_NO_SERVICES)
}

/// Set a timer (stub for native testing): there is no kernel, so nothing is
/// set, and the call succeeds.
#[cfg(not(target_arch = "wasm32"))]
pub fn timer_set(_request: &crate::types::TimerRequest) -> Result<(), i32> {
    Ok(())
}

/// Cancel a timer (stub for native testing): there was none.
#[cfg(not(target_arch = "wasm32"))]
pub fn timer_cancel(_name: &str) -> Result<bool, i32> {
    Ok(false)
}

/// Read a timer (stub for native testing): none.
#[cfg(not(target_arch = "wasm32"))]
pub fn timer_get(_name: &str) -> Result<Option<crate::types::TimerInfo>, i32> {
    Ok(None)
}

/// Filter text through a text format (stub for native testing).
///
/// There is no kernel to ask, so this answers `ERR_TEXT_FORMAT_UNKNOWN` rather
/// than return the text unfiltered as if it were safe.
#[cfg(not(target_arch = "wasm32"))]
pub fn filter_text(_text: &str, _format: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_TEXT_FORMAT_UNKNOWN)
}

/// Queue a text message (stub for native testing).
///
/// There is no kernel to send through, so this answers
/// `ERR_MESSAGE_NOT_CONFIGURED` rather than pretend a message was queued.
#[cfg(not(target_arch = "wasm32"))]
pub fn message_send(_to: &str, _body: &str) -> Result<String, i32> {
    Err(crate::host_errors::ERR_MESSAGE_NOT_CONFIGURED)
}

/// Execute a DML statement (stub for native testing, always returns 0).
#[cfg(not(target_arch = "wasm32"))]
pub fn execute_raw(_sql: &str, _params: &[serde_json::Value]) -> Result<u64, i32> {
    Ok(0)
}

/// Execute a SELECT query (stub for native testing, always returns empty array).
#[cfg(not(target_arch = "wasm32"))]
pub fn query_raw(_sql: &str, _params: &[serde_json::Value]) -> Result<String, i32> {
    Ok("[]".to_string())
}

/// Make an AI request (stub for native testing, returns a mock response).
#[cfg(not(target_arch = "wasm32"))]
pub fn ai_request(_request: &crate::types::AiRequest) -> Result<crate::types::AiResponse, i32> {
    Ok(crate::types::AiResponse::new(
        "Mock AI response".to_string(),
        "test-model".to_string(),
        crate::types::AiUsage::default(),
        0,
        Some("stop".to_string()),
    ))
}

// --------------------------------------------------------------------------
// Translations (`item-api`, B80)
// --------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "trovato:kernel/item-api")]
unsafe extern "C" {
    #[link_name = "visible-items"]
    fn __item_visible(
        ids_ptr: i32,
        ids_len: i32,
        op_ptr: i32,
        op_len: i32,
        out_ptr: i32,
        out_max_len: i32,
    ) -> i32;

    #[link_name = "list-translations"]
    fn __item_list_translations(ids_ptr: i32, ids_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "save-translation"]
    fn __item_save_translation(in_ptr: i32, in_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

    #[link_name = "delete-translation"]
    fn __item_delete_translation(id_ptr: i32, id_len: i32, lang_ptr: i32, lang_len: i32) -> i32;
}

/// The translations of up to 100 items that the user the plugin is acting for
/// may view, by item in the order given and then by language, in one call.
/// `fields` in each has the field tier applied. Needs `item-api`; from cron or a
/// queue worker, `item_background`.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API". More than 100
/// ids is [`crate::host_errors::ERR_PARAM_DESERIALIZE`].
#[cfg(target_arch = "wasm32")]
pub fn list_translations(item_ids: &[&str]) -> Result<Vec<crate::types::ItemTranslation>, i32> {
    let json =
        serde_json::to_string(item_ids).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    item_call(|out, max| unsafe {
        __item_list_translations(json.as_ptr() as i32, json.len() as i32, out, max)
    })
}

/// Create or replace an item's translation into one language, through the
/// kernel's item service: decided as an edit (`edit` access, or `translate
/// content` and `view`), field-gated, and then `tap_item_update` fires on the
/// other plugins and the item cache drops the item.
///
/// `translation` is `{"item_id", "language", "title", "fields"}`; `fields`
/// holds the translated values and is replaced whole. The language must be one
/// of the site's and not the item's own.
///
/// On a type with a moderation workflow the words go through it, as an item
/// saved without a `moderation_state` does: a first translation is a draft, and
/// a later save stays in the state the words are in, or is a draft beside
/// published words the user may not publish. What comes back are the
/// words as saved, on the site or not.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API":
/// [`ERR_ITEM_NOT_FOUND`](crate::host_errors::ERR_ITEM_NOT_FOUND),
/// [`ERR_ITEM_ACCESS_DENIED`](crate::host_errors::ERR_ITEM_ACCESS_DENIED), and
/// [`ERR_PARAM_DESERIALIZE`](crate::host_errors::ERR_PARAM_DESERIALIZE) for a
/// language it cannot be translated into or an empty title.
#[cfg(target_arch = "wasm32")]
pub fn save_translation(
    translation: &serde_json::Value,
) -> Result<crate::types::ItemTranslation, i32> {
    let json =
        serde_json::to_string(translation).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    item_call(|out, max| unsafe {
        __item_save_translation(json.as_ptr() as i32, json.len() as i32, out, max)
    })
}

/// Remove an item's translation in one language, decided as
/// [`save_translation`] is. `Ok(true)` when there was one to remove. On a type
/// with a moderation workflow this is its move from published to archived.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API".
#[cfg(target_arch = "wasm32")]
pub fn delete_translation(item_id: &str, language: &str) -> Result<bool, i32> {
    let result = unsafe {
        __item_delete_translation(
            item_id.as_ptr() as i32,
            item_id.len() as i32,
            language.as_ptr() as i32,
            language.len() as i32,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        Ok(result == 1)
    }
}

/// Which of `ids` the user the plugin is acting for may perform `operation`
/// (`"view"`, `"edit"`, `"delete"`) on, in the order given, decided by the
/// kernel's item access check in one batched read. Ids naming no item are
/// dropped. Use it on the ids a `query_raw` listing found, before showing
/// a title, a link or a count. At most 1,000 ids per call. From cron or a
/// queue worker, `item_background` returns every id that exists.
///
/// # Errors
///
/// A host error code; see [`crate::host_errors`], "Item API". More than 1,000
/// ids is [`crate::host_errors::ERR_ITEM_VISIBLE_IDS_TOO_MANY`].
#[cfg(target_arch = "wasm32")]
pub fn visible_items(ids: &[String], operation: &str) -> Result<Vec<String>, i32> {
    let json = serde_json::to_string(ids).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
    item_call(|out, max| unsafe {
        __item_visible(
            json.as_ptr() as i32,
            json.len() as i32,
            operation.as_ptr() as i32,
            operation.len() as i32,
            out,
            max,
        )
    })
}

/// Filter item ids by access (stub for native testing, returns the input).
#[cfg(not(target_arch = "wasm32"))]
pub fn visible_items(ids: &[String], _operation: &str) -> Result<Vec<String>, i32> {
    Ok(ids.to_vec())
}

/// List translations (stub for native testing, always empty).
#[cfg(not(target_arch = "wasm32"))]
pub fn list_translations(_item_ids: &[&str]) -> Result<Vec<crate::types::ItemTranslation>, i32> {
    Ok(Vec::new())
}

/// Save a translation (stub for native testing, always not found).
#[cfg(not(target_arch = "wasm32"))]
pub fn save_translation(
    _translation: &serde_json::Value,
) -> Result<crate::types::ItemTranslation, i32> {
    Err(crate::host_errors::ERR_ITEM_NOT_FOUND)
}

/// Delete a translation (stub for native testing, always nothing removed).
#[cfg(not(target_arch = "wasm32"))]
pub fn delete_translation(_item_id: &str, _language: &str) -> Result<bool, i32> {
    Ok(false)
}

/// The structured `db` calls, on the plugin's own tables.
///
/// Each is confined to the plugin's effective allowlist (the tables its
/// migrations create and its `db_tables`), under the kernel's protected floor;
/// a table outside it is [`crate::host_errors::ERR_TABLE_NOT_DECLARED`]. No
/// `raw_sql` is needed. Content is not written here: the item tables, and
/// `item_translation` which shows the translations among them and is only read,
/// belong to [`crate::host::save_item`] and [`crate::host::save_translation`],
/// which decide access, fire the item taps and keep the cache right.
///
/// A `where` is a map (each key equal to its value) or an array of
/// `{"field", "op", "value"}` conditions, ANDed, with `op` one of `=`, `!=`,
/// `<`, `<=`, `>`, `>=`, `in`, `not_in`, `is_null`, `is_not_null`. An empty
/// `where`, an unknown op or an empty `in` list is refused, so none can mean
/// every row.
///
/// Values bind as JSON types: a string binds as text, and a string compared
/// with or stored into a column that is not text (a `uuid`, a number,
/// `jsonb`) is cast to the column's type by the kernel (0.107.0, BG54a).
///
/// On a hosted network's site host, a call over a table whose rows each belong
/// to one site (the kernel's per site tables, and a plugin's own tables listed
/// in `[capabilities] site_tables`) reads that site's rows only and stores
/// that site.
pub mod db {
    /// The item id the native `similarity_search` stub answers with.
    #[cfg(not(target_arch = "wasm32"))]
    pub const STUB_SIMILARITY_ID: &str = "00000000-0000-0000-0000-0000000000aa";

    #[cfg(target_arch = "wasm32")]
    #[link(wasm_import_module = "trovato:kernel/db")]
    unsafe extern "C" {
        #[link_name = "select"]
        fn __db_select(q_ptr: i32, q_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

        #[link_name = "insert"]
        fn __db_insert(
            t_ptr: i32,
            t_len: i32,
            d_ptr: i32,
            d_len: i32,
            out_ptr: i32,
            out_max_len: i32,
        ) -> i32;

        #[link_name = "update"]
        fn __db_update(
            t_ptr: i32,
            t_len: i32,
            d_ptr: i32,
            d_len: i32,
            w_ptr: i32,
            w_len: i32,
        ) -> i64;

        #[link_name = "delete"]
        fn __db_delete(t_ptr: i32, t_len: i32, w_ptr: i32, w_len: i32) -> i64;

        #[link_name = "upsert"]
        fn __db_upsert(
            t_ptr: i32,
            t_len: i32,
            d_ptr: i32,
            d_len: i32,
            c_ptr: i32,
            c_len: i32,
            out_ptr: i32,
            out_max_len: i32,
        ) -> i32;

        #[link_name = "insert-many"]
        fn __db_insert_many(t_ptr: i32, t_len: i32, r_ptr: i32, r_len: i32) -> i64;

        #[link_name = "batch"]
        fn __db_batch(o_ptr: i32, o_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

        #[link_name = "similarity-search"]
        fn __db_similarity_search(r_ptr: i32, r_len: i32, out_ptr: i32, out_max_len: i32) -> i32;

        #[link_name = "store-embedding"]
        fn __db_store_embedding(r_ptr: i32, r_len: i32, out_ptr: i32, out_max_len: i32) -> i32;
    }

    #[cfg(target_arch = "wasm32")]
    fn json(value: &serde_json::Value) -> Result<String, i32> {
        serde_json::to_string(value).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)
    }

    #[cfg(target_arch = "wasm32")]
    fn rows(result: i64) -> Result<u64, i32> {
        if result < 0 {
            Err(result as i32)
        } else {
            Ok(result as u64)
        }
    }

    /// `{"table", "columns", "where", "order": [{"column", "direction"}],
    /// "limit"}`; `where` here is a map. The rows, as JSON objects.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database".
    #[cfg(target_arch = "wasm32")]
    pub fn select(query: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        let q = json(query)?;
        super::item_call(|out, max| unsafe {
            __db_select(q.as_ptr() as i32, q.len() as i32, out, max)
        })
    }

    /// Insert one row; returns it (`RETURNING *`), in a one-element array.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database".
    #[cfg(target_arch = "wasm32")]
    pub fn insert(table: &str, data: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        let d = json(data)?;
        super::item_call(|out, max| unsafe {
            __db_insert(
                table.as_ptr() as i32,
                table.len() as i32,
                d.as_ptr() as i32,
                d.len() as i32,
                out,
                max,
            )
        })
    }

    /// Update the rows `where` matches; returns how many.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database".
    #[cfg(target_arch = "wasm32")]
    pub fn update(
        table: &str,
        data: &serde_json::Value,
        where_: &serde_json::Value,
    ) -> Result<u64, i32> {
        let (d, w) = (json(data)?, json(where_)?);
        rows(unsafe {
            __db_update(
                table.as_ptr() as i32,
                table.len() as i32,
                d.as_ptr() as i32,
                d.len() as i32,
                w.as_ptr() as i32,
                w.len() as i32,
            )
        })
    }

    /// Delete the rows `where` matches; returns how many.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database".
    #[cfg(target_arch = "wasm32")]
    pub fn delete(table: &str, where_: &serde_json::Value) -> Result<u64, i32> {
        let w = json(where_)?;
        rows(unsafe {
            __db_delete(
                table.as_ptr() as i32,
                table.len() as i32,
                w.as_ptr() as i32,
                w.len() as i32,
            )
        })
    }

    /// Insert a row, or on a conflict over `{"target": [cols]}` update it:
    /// `"update": [cols]` names the columns to change, every other column of
    /// the row when absent. Returns the row, in a one-element array.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database".
    #[cfg(target_arch = "wasm32")]
    pub fn upsert(
        table: &str,
        data: &serde_json::Value,
        conflict: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, i32> {
        let (d, c) = (json(data)?, json(conflict)?);
        super::item_call(|out, max| unsafe {
            __db_upsert(
                table.as_ptr() as i32,
                table.len() as i32,
                d.as_ptr() as i32,
                d.len() as i32,
                c.as_ptr() as i32,
                c.len() as i32,
                out,
                max,
            )
        })
    }

    /// Insert up to 500 rows, each naming the same columns, in one statement:
    /// all of them or none. Returns how many.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database". More than 500
    /// rows is [`crate::host_errors::ERR_DB_BATCH_TOO_LARGE`].
    #[cfg(target_arch = "wasm32")]
    pub fn insert_many(table: &str, rows_: &[serde_json::Value]) -> Result<u64, i32> {
        let r = serde_json::to_string(rows_).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
        rows(unsafe {
            __db_insert_many(
                table.as_ptr() as i32,
                table.len() as i32,
                r.as_ptr() as i32,
                r.len() as i32,
            )
        })
    }

    /// Run 1 to 50 writes on the plugin's own tables in one transaction: all of
    /// them or none. Each op is `{"op": "insert", "table", "data"}`,
    /// `{"op": "update", "table", "set"?, "add"?, "where", "guard"?}`,
    /// `{"op": "delete", "table", "where", "guard"?}` or
    /// `{"op": "upsert", "table", "data", "conflict"}`, taking what the single
    /// call takes. `add` maps a column to an integer delta written as
    /// `col = col + n`. `guard: true` rolls the whole batch back when that
    /// update or delete matches no row. Ops run in order and cannot refer to
    /// one another's results. Returns one entry per op: the row for an insert
    /// or upsert, `{"rows": n}` for an update or delete.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database". Nothing is
    /// written on any of them: [`crate::host_errors::ERR_DB_GUARD_UNMATCHED`] for
    /// a guard that matched no row, [`crate::host_errors::ERR_DB_CONSTRAINT`] for
    /// a unique or exclusion violation, and
    /// [`crate::host_errors::ERR_DB_BATCH_TOO_LARGE`] for more than 50 ops.
    #[cfg(target_arch = "wasm32")]
    pub fn batch(ops: &[serde_json::Value]) -> Result<Vec<serde_json::Value>, i32> {
        let o = serde_json::to_string(ops).map_err(|_| crate::host_errors::ERR_SDK_SERIALIZE)?;
        super::item_call(|out, max| unsafe {
            __db_batch(o.as_ptr() as i32, o.len() as i32, out, max)
        })
    }

    /// Rank the rows of an embedding table this plugin owns by cosine distance
    /// to `vector`: `{"table", "vector", "model", "limit", "network_wide"?}`.
    /// Returns `{item_id}` objects, nearest first (`limit` at most 50000), scoped
    /// by the kernel to the request's site.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database":
    /// `ERR_TABLE_NOT_DECLARED` for a table this plugin does not own.
    #[cfg(target_arch = "wasm32")]
    pub fn similarity_search(request: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        let q = json(request)?;
        // A row is about 54 bytes: size the buffer from the limit asked for, so a
        // small answer costs little and a large pool still fits.
        let limit = request["limit"].as_u64().unwrap_or(0) as usize;
        let size = limit.saturating_mul(64).saturating_add(1024);
        super::item_call_sized(size, |out, max| unsafe {
            __db_similarity_search(q.as_ptr() as i32, q.len() as i32, out, max)
        })
    }

    /// Similarity search (stub for native testing, answers one fixed row so a
    /// test can tell a request that was sent from one that was not).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn similarity_search(_request: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        Ok(vec![serde_json::json!({"item_id": STUB_SIMILARITY_ID})])
    }

    /// Store one embedding in a table this plugin owns:
    /// `{"table", "item_id", "field_name", "model", "vector"}`. The row replaces
    /// the one of the same item, field and model; its site is the item's.
    /// Returns the rows written, empty when the item does not exist on the
    /// request's site. For the `trovato_semantic` plugin only.
    ///
    /// # Errors
    ///
    /// A host error code; see [`crate::host_errors`], "Database":
    /// `ERR_TABLE_NOT_DECLARED` for a table this plugin does not own, or any
    /// plugin other than `trovato_semantic`.
    #[cfg(target_arch = "wasm32")]
    pub fn store_embedding(request: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        let q = json(request)?;
        super::item_call(|out, max| unsafe {
            __db_store_embedding(q.as_ptr() as i32, q.len() as i32, out, max)
        })
    }

    /// Store an embedding (stub for native testing, answers one row).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn store_embedding(_request: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        Ok(vec![serde_json::json!({"item_id": STUB_SIMILARITY_ID})])
    }

    /// Batch (stub for native testing, answers one empty row per op).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn batch(ops: &[serde_json::Value]) -> Result<Vec<serde_json::Value>, i32> {
        Ok(ops.iter().map(|_| serde_json::json!({})).collect())
    }

    /// Select (stub for native testing, always no rows).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn select(_query: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        Ok(Vec::new())
    }

    /// Insert (stub for native testing, returns the data as the row).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn insert(_table: &str, data: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
        Ok(vec![data.clone()])
    }

    /// Update (stub for native testing, no rows).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn update(
        _table: &str,
        _data: &serde_json::Value,
        _where: &serde_json::Value,
    ) -> Result<u64, i32> {
        Ok(0)
    }

    /// Delete (stub for native testing, no rows).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn delete(_table: &str, _where: &serde_json::Value) -> Result<u64, i32> {
        Ok(0)
    }

    /// Upsert (stub for native testing, returns the data as the row).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn upsert(
        _table: &str,
        data: &serde_json::Value,
        _conflict: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, i32> {
        Ok(vec![data.clone()])
    }

    /// Insert many (stub for native testing, counts the rows).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn insert_many(_table: &str, rows: &[serde_json::Value]) -> Result<u64, i32> {
        Ok(rows.len() as u64)
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn http_request_stub_returns_mock() {
        let request = crate::types::HttpRequest::get("https://example.com");
        let response = http_request(&request).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "[]");
    }

    #[test]
    fn execute_raw_stub_returns_zero() {
        let result = execute_raw("UPDATE item SET status = 1", &[]);
        assert_eq!(result.unwrap(), 0);
    }

    #[test]
    fn query_raw_stub_returns_empty() {
        let result = query_raw("SELECT 1", &[]);
        assert_eq!(result.unwrap(), "[]");
    }

    #[test]
    fn execute_raw_with_params() {
        let params = vec![serde_json::json!(42), serde_json::json!("hello")];
        let result = execute_raw("UPDATE foo SET bar = $1 WHERE name = $2", &params);
        assert_eq!(result.unwrap(), 0);
    }

    #[test]
    fn current_user_id_stub_returns_empty() {
        assert!(current_user_id().is_empty());
    }

    #[test]
    fn current_user_has_permission_stub_returns_true() {
        assert!(current_user_has_permission("use ai"));
    }

    #[test]
    fn variables_get_stub_returns_default() {
        let result = variables_get("some.key", "fallback").unwrap();
        assert_eq!(result, "fallback");
    }

    #[test]
    fn variables_set_stub_succeeds() {
        assert!(variables_set("some.key", "value").is_ok());
    }

    #[test]
    fn queue_push_stub_succeeds() {
        let result = queue_push("emails", &serde_json::json!({"to": "x@example.com"}));
        assert!(result.is_ok());
    }

    #[test]
    fn crypto_sha256_stub_is_callable() {
        assert!(crypto_sha256("abc").is_ok());
    }

    #[test]
    fn crypto_hmac_sha256_stub_is_callable() {
        assert!(crypto_hmac_sha256("key", "message").is_ok());
    }

    #[test]
    fn crypto_random_bytes_stub_is_callable() {
        assert!(crypto_random_bytes(16).is_ok());
    }

    #[test]
    fn crypto_constant_time_eq_stub_compares() {
        assert!(crypto_constant_time_eq("secret", "secret"));
        assert!(!crypto_constant_time_eq("secret", "guess"));
    }

    #[test]
    fn invoke_stub_reports_target_not_found() {
        let result = invoke("other_plugin", "some_fn", "{}");
        assert!(result.is_err());
        assert!(result.unwrap_err().starts_with("target-not-found"));
    }

    #[test]
    fn plugin_exists_stub_returns_false() {
        assert!(!plugin_exists("other_plugin"));
    }

    /// RFC 4648 §10's own vectors, which is the point of hand-writing the encoder
    /// rather than trusting it.
    #[test]
    fn base64_encode_matches_the_rfc_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn base64_encode_covers_the_whole_alphabet_and_high_bytes() {
        // 0x00..=0xFF exercises every 6-bit group, including the `+` and `/`
        // characters an incomplete alphabet would get wrong.
        let all: Vec<u8> = (0u8..=255).collect();
        let encoded = base64_encode(&all);
        assert_eq!(encoded.len(), 344);
        assert!(encoded.contains('+'), "{encoded}");
        assert!(encoded.contains('/'), "{encoded}");
        assert!(encoded.starts_with("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g"));
        // Padding: 256 is not a multiple of 3, so the last group is short.
        assert!(encoded.ends_with("=="), "{encoded}");
    }

    #[test]
    fn a_mail_request_carries_its_attachments_base64_encoded() {
        let attachments = vec![crate::types::MailAttachment::text("notes.txt", "hi")];

        let json = mail_request_json("Subject", "Body", &attachments, None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed["subject"], "Subject");
        assert_eq!(parsed["body"], "Body");
        assert_eq!(parsed["attachments"][0]["filename"], "notes.txt");
        assert_eq!(parsed["attachments"][0]["content_type"], "text/plain");
        assert_eq!(parsed["attachments"][0]["bytes_base64"], "aGk=");
    }

    #[test]
    fn a_mail_request_with_no_attachments_still_carries_the_field() {
        let json = mail_request_json("Subject", "Body", &[], None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed["attachments"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn a_mail_request_without_a_reply_address_carries_no_reply_to_field() {
        let json = mail_request_json("Subject", "Body", &[], None).unwrap();

        assert_eq!(
            json, r#"{"subject":"Subject","body":"Body","attachments":[]}"#,
            "a request with no reply address is what it was before the field existed"
        );
    }

    #[test]
    fn a_mail_request_carries_the_reply_address_it_was_given() {
        let json = mail_request_json("Subject", "Body", &[], Some("visitor@example.test")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed["reply_to"], "visitor@example.test");
    }

    #[test]
    fn the_native_mail_stub_builds_the_request_rather_than_skipping_it() {
        assert!(mail_send_to_site_contacts("Subject", "Body", &[]).is_ok());
    }

    #[test]
    fn ai_request_stub_returns_mock() {
        use crate::types::{AiMessage, AiRequest};

        let request = AiRequest::chat(vec![AiMessage::user("Hello")]);

        let response = ai_request(&request).unwrap();
        assert_eq!(response.content, "Mock AI response");
        assert_eq!(response.model, "test-model");
        assert_eq!(response.finish_reason.as_deref(), Some("stop"));
    }
}
