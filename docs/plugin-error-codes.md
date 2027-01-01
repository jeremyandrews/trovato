# Plugin Error Codes Reference

When a host function call fails, it returns a negative `i32` error code. This document explains each code and how to handle it.

The authoritative source is `crates/plugin-sdk/src/host_errors.rs`.

## General Host Errors

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -1 | `ERR_MEMORY_MISSING` | WASM module does not export `"memory"` | Plugin build issue — ensure the WASM target exports memory |
| -2 | `ERR_PARAM1_READ` | First parameter read failed (UTF-8 or out-of-bounds) | Plugin code bug — check string parameter encoding |
| -3 | `ERR_PARAM2_OR_OUTPUT` | Second parameter or output write failed | Buffer too small or out of bounds |
| -4 | `ERR_PARAM3_READ` | Third parameter read failed | Check extra parameters (DB params, etc.) |
| -10 | `ERR_NO_SERVICES` | Tap executed without request context | Only occurs in background taps without AppState |

## Database Errors

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -11 | `ERR_DDL_REJECTED` | SQL statement rejected (CREATE, DROP, ALTER, etc., or a function raw SQL may not call) | Use `execute_raw()` for DML; `query_raw()` for SELECT only; call only the [listed functions](plugin-capabilities.md#functions-raw-sql-may-call) |
| -12 | `ERR_SQL_FAILED` | SQL execution failed (syntax, constraint, timeout) | Review query; check statement timeout (5s for plugins) and lock timeout (2s) |
| -13 | `ERR_SERIALIZE_FAILED` | Result serialization to JSON failed | Kernel bug — file issue |
| -14 | `ERR_PARAM_DESERIALIZE` | JSON parameter deserialization failed | Check parameter JSON format |
| -15 | `ERR_INVALID_IDENTIFIER` | Invalid table or column name | Names must match `[a-zA-Z_][a-zA-Z0-9_]*` |
| -82 | `ERR_DB_BATCH_TOO_LARGE` | `insert-many` was given more than 500 rows, `batch` more than 50 ops or a `batch` answer too large for the output buffer (rolled back), or `search-index-enqueue` more than 10,000 ids; nothing was written (added by B80; B218) | Split the batch |
| -87 | `ERR_DB_GUARD_UNMATCHED` | A guarded `update` or `delete` of `batch` matched no row; the whole batch was rolled back (added by B491) | Treat it as "the condition no longer holds", for example a balance that is too low |
| -88 | `ERR_DB_CONSTRAINT` | A unique or exclusion constraint refused a write of `batch`; the whole batch was rolled back (added by B491) | Treat it as "this fact was already recorded" |
| -89 | `ERR_DB_RESULT_TOO_LARGE` | A statement returned more rows or bytes than one statement of a plugin may (10,000 rows, 16 MB, both settings), a write's `RETURNING` included; no rows are handed over and a write was rolled back (added by B365) | Read a page at a time, with a `limit` and a condition on the last key seen |

An array `where` on `update` or `delete` that is empty, names an unknown op, or has an empty `in` list is `-14`, as are a `batch` that is empty or holds a malformed op, an `update` op with neither `set` nor `add`, `insert-many` rows that disagree on their columns, and a `search-index-enqueue` argument that is not a JSON array of UUIDs.

## AI API Errors

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -20 | `ERR_AI_NO_PROVIDER` | No provider configured for this operation type | Admin must configure a provider in AI settings |
| -21 | `ERR_AI_REQUEST_FAILED` | HTTP request to AI provider failed, or the AI settings could not be read | Check provider availability; retry later |
| -22 | `ERR_AI_RATE_LIMITED` | Rate limit exceeded (provider or local) | Wait and retry; check rate limit configuration |
| -23 | `ERR_AI_INVALID_REQUEST` | Malformed `AiRequest` JSON | Check AiRequest structure and message roles |
| -24 | `ERR_AI_AUTH_FAILED` | Provider returned 401/403 | Check API key configuration |
| -25 | `ERR_AI_PROVIDER_ERROR` | Provider returned non-2xx error | Check provider status; review request parameters |
| -26 | `ERR_AI_BUDGET_EXCEEDED` | Token budget exceeded for current period | Wait for budget reset or increase limit in admin |
| -27 | `ERR_AI_PERMISSION_DENIED` | User lacks AI permission | Grant `use ai` or operation-specific permission |
| -29 | `ERR_AI_DISABLED` | `ai_disabled`: AI is turned off by policy | Skip the work and log once per job |

## HTTP API Errors

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -30 | `ERR_HTTP_REQUEST_FAILED` | Network/DNS/connection error | Check endpoint availability |
| -31 | `ERR_HTTP_TIMEOUT` | Request timed out (30s default) | Reduce response time or increase timeout |
| -32 | `ERR_HTTP_INVALID_URL` | URL malformed or blocked (SSRF prevention) | Use public HTTPS URLs only |
| -33 | `ERR_HTTP_RESPONSE_TOO_LARGE` | Response body exceeded buffer | Reduce response size |

The one-shot `http.request` (byte-identical, unchanged) uses `-30`..`-33` above. The
additive streaming trio `http.http-open` / `http.http-read` / `http.http-close`
(P11e / D-49, D-50) — for bodies too large to buffer whole in WASM — shares
`-30`..`-33` on open and adds:

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -37 | `ERR_HTTP_HANDLE_INVALID` | Handle unknown, already closed, or from another tap call (handles are Store-scoped) | Only read/close a handle from the same call that opened it |
| -38 | `ERR_HTTP_STREAM_READ_FAILED` | Network error reading the next body chunk | Transient — reopen and retry |
| -39 | `ERR_HTTP_TRANSFER_BUDGET` | Fetch exceeded the manifest-declared, kernel-capped total-transfer ceiling (preflight or mid-stream) | Raise `http_max_transfer` (≤ 16 MB) or fetch less |
| -40 | `ERR_HTTP_TOO_MANY_HANDLES` | This call already holds the max concurrent open handles | Close a handle before opening another |

Streaming semantics (D-49/D-50): `http-open` returns an opaque Store-scoped handle;
`http-read` returns ≤ 64 KB per call (the tap I/O buffer), `0` = EOF; `http-close`
releases the connection. The same SSRF fence as `request` applies on open. Total
bytes are bounded by the plugin's `http_max_transfer` capability (default 1 MB,
kernel max 16 MB); the old 60 s ceiling becomes a total-transfer wall-clock budget
plus a per-read timeout, and a background tap is additionally bounded by the 150 s
epoch (the epoch cuts CPU, the transfer budget cuts the wire). Inherited, unchanged
gaps: the SSRF fence is literal-string / IP-literal based — DNS-rebinding (TOCTOU)
and redirect re-validation remain out of scope and are not widened by this surface.

## Item API Errors

`get-item`, `save-item`, `delete-item`, `query-items` and, since B80,
`list-translations`, `save-translation` and `delete-translation` (SDK: `get_item`,
`save_item`, `delete_item`, `query_items`, `list_translations`,
`save_translation`, `delete_translation`). They also return the general codes
above and `-12`, `-13`, `-14` from the database table. A translation write
returns `-14` for a language the site does not have, or the item's own, and
`-62` for an item id that names no item.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -60 | `ERR_ITEM_ACCESS_DENIED` | The user the plugin acts for may not make this write: no `edit` or `delete` access, no `create {type} content`, a field they may not edit, or a publish change without `publish content`; on a type with a moderation workflow, a move of the item, or of its translation, that they have no transition for. Also any call made while an access decision is in progress, and, on a site's own host, a structured `db` write to a table whose rows take their item's site (`book_page`, `editing_lock`, `doc_ingest_status`) that names an item the site does not hold. Never returned by a read: a denied read is `null`, like a missing item | Do the work on behalf of a user who may, or from a background context with `item_background` |
| -61 | `ERR_ITEM_BACKGROUND_DENIED` | Called from cron or a queue worker without the `item_background` capability | Declare `item_background = true` in `[capabilities]` if the plugin needs kernel authority there |
| -62 | `ERR_ITEM_NOT_FOUND` | `delete-item` was given an id that names no item | Treat as already deleted if that is what you meant |
| -63 | `ERR_ITEM_WRITE_DEPTH` | A write made from inside item write taps nested 4 deep | A tap that writes items should not depend on a chain of other plugins' taps writing in turn |
| -64 | `ERR_ITEM_SERVICE_UNAVAILABLE` | The dispatch path carries no item service, so nothing was decided or written; the server log names the plugin and the call | A kernel wiring fault or a test harness that never bound one, not a plugin error: report it |
| -65 | `ERR_ITEM_INVALID_FIELDS` | `save-item` was refused by the field value check every item write runs: a field holds more values than its `cardinality` allows, or a `CategoryReference` field holds something that is not a tag of its category. Also the answer for an item that is not content saved in a stage or moved to one. Also the answer for `delete-item` of a media item a published item or an open stage revision uses, which only the media library deletes. Nothing was written | Send no more values than the field's cardinality, and only tag ids of the field's category, as a list |
| -67 | `ERR_ITEM_SEARCH_IDS_TOO_MANY` | `search-items` was given more than 10,000 `item_ids` to restrict the search to. Nothing was searched; the list is refused, never truncated | Search in slices, or restrict by something the search itself can narrow (`types`) |
| -68 | `ERR_ITEM_VISIBLE_IDS_TOO_MANY` | `visible-items` was given more than 1,000 item ids. Nothing was decided; the list is refused, never truncated | Ask in slices of at most 1,000 ids |
| -69 | `ERR_ITEM_CHANGED` | `save-item` named an `expected_revision_id` that is no longer the item's latest revision: somebody saved the item after the plugin read it. Nothing was written. Also a save of a profile, or a save or a deletion of a translation of one, while somebody changes or deletes its account or the writer's | Read the item again and decide again on what it says now, a few times at most: an item with a draft ahead of its published revision answers this until the draft is published or discarded. For a profile, try again later, and not inside `tap_user_delete`: the deletion waits for the tap |
| -78 | `ERR_ITEM_ADDRESS_TAKEN` | `save-item` asked for an `address` that is one of the kernel's own paths or another page's address on the item's stage. Nothing was written, unless another request took it between the check and the write: then the item is saved without it | Ask for another address |

## Text Format Errors

Returned by `host::filter_text` (`trovato:kernel/text-format`, added by B71).

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -70 | `ERR_TEXT_FORMAT_NOT_PERMITTED` | The user the plugin acts for may not use this format | Filter with a format they may use; `plain_text` always works |
| -71 | `ERR_TEXT_FORMAT_UNKNOWN` | No such format | Use a format listed at `/admin/config/formats`; `plain_text` always exists |
| -72 | `ERR_TEXT_FORMAT_TOO_LARGE` | The filtered text is larger than the output buffer | Filter smaller pieces |

## Query Errors

`query.run` (added by B80). It also returns `-12` when a statement fails or runs
past the 5 second timeout, `-14` for JSON that is not a definition or options
object, `-16` for a table outside the plugin's allowlist, and `-61` for a content
read from cron or the queue without `item_background`.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -80 | `ERR_QUERY_INVALID` | The definition is refused: `stage_aware = false` on content, an include, `semantic_similarity`, a plugin-table base joining content, a `url` filter other than `equals` or `in`, or anything the gather validator rejects | The host log names the reason; see `docs/design/plugin-query-surface.md` |
| -81 | `ERR_QUERY_BOUND` | More than 100 rows per call, 32 filters (grouped ones and `having` included), 8 sorts, 3 relationships, filter groups nested past 3, or more than 8 `group_by` columns or aggregates | Page with `page`, or split the query |

## Vote Errors

Returned by `host::cast_vote` and `host::retract_vote` (`trovato:kernel/vote`,
added by BG172). They also return `-12` when the write fails and `-14` for a
request that is not valid JSON.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -116 | `ERR_VOTE_NOT_FOUND` | No such vote kind or target, or the user may not view the target | Answer as for a missing page |
| -117 | `ERR_VOTE_DENIED` | Not signed in, no `vote <kind>`, the user's own content, or a call from cron, a queue worker or a `tap_vote` handler | Offer the vote only where it is allowed |
| -118 | `ERR_VOTE_INVALID` | The value or reaction does not fit the kind, or the kind takes no votes on this target | Fix the request or the kind |
| -119 | `ERR_VOTE_RATE_LIMITED` | Over 60 casts, changes and retracts a minute | Ask the user to wait |

## Vocabulary Errors

Returned by `host::create_owned_vocabulary`, `host::list_owned_vocabularies`,
`host::find_tags` and `host::add_tag` (`trovato:kernel/vocabulary`, added by
B108; the tag calls by BG172). They also return `-12` when the
write or read fails and `-14` for a request that is not valid JSON.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -90 | `ERR_VOCABULARY_OWNER_UNDECLARED` | The owner type is not one this plugin declares under `[[vocabulary_owners]]` | Declare it in the manifest |
| -91 | `ERR_VOCABULARY_INVALID` | The id is not a machine name of at most 32 characters, the label is empty, or the owner id is empty or longer than 255. For the tag calls: over 1,000 names, an empty label or one over 255 characters, or a slug that is not lowercase letters, digits and hyphens | Fix the request |
| -92 | `ERR_VOCABULARY_EXISTS` | A vocabulary with this id exists | Put the owner in the id, or list the owner's vocabularies first |
| -93 | `ERR_VOCABULARY_DENIED` | The acting user may not add a tag to this vocabulary | Grant `create category terms` to the role, or offer only the tags there are |
| -94 | `ERR_VOCABULARY_NOT_FOUND` | This site has no such vocabulary, or it is the workflow stages' | Create or import the vocabulary |
| -115 | `ERR_VOCABULARY_TAG_EXISTS` | Another tag of the vocabulary has this slug | Choose another slug, or send none and the kernel makes a free one |

## Crypto API JWT Signing Errors

Returned by `host::crypto_sign_jwt_es256` (`trovato:kernel/crypto-api`
`sign-jwt-es256`, added by B273). The key material never crosses into WASM
memory and never appears in a log or an error.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -83 | `ERR_CRYPTO_KEY_UNMAPPED` | No key is mapped for this plugin under this `key-ref` — the same answer for a key mapped to a different plugin | Ask the operator to map the key under this plugin's name in `crypto_signing_keys` |
| -84 | `ERR_CRYPTO_KEY_INVALID` | The mapped key is not a usable P-256 PKCS#8 private key | Ask the operator to check the key's curve and format |
| -85 | `ERR_CRYPTO_JWT_INVALID_JSON` | `header` or `claims` was not valid JSON | Fix the header/claims JSON |
| -86 | `ERR_CRYPTO_JWT_ALG_OVERRIDE` | The header named an `alg` other than `ES256` | Omit `alg`, or name `ES256` — the host never signs under anything else |

## Timer Errors

Returned by `host::timer_set` (`trovato:kernel/timer` `set`, added by B278).
`get` returns `-103` (`ERR_SDK_OUTPUT_BUFFER_EXCEEDED`) rather than a timer cut
short if it does not fit the output buffer, which a payload within the
ceiling always does.
`set` also returns `-12` when the write fails and `-14` for a request that is
not valid JSON; `cancel` and `get` return `-12` when the read or write fails.
See [plugin-timers.md](plugin-timers.md).

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -95 | `ERR_TIMER_INVALID` | The name is empty, longer than 255 bytes or has a control character, or the time is not a valid second | Fix the request |
| -96 | `ERR_TIMER_PAYLOAD_TOO_LARGE` | The payload's JSON is over the site's `max_payload_bytes` (default 4096, at most 65536) | Carry an id and read the rest in the handler |
| -97 | `ERR_TIMER_REPEAT_TOO_SHORT` | The repeat interval is under the site's `min_repeat_secs` (default 60) | Repeat less often, or use cron |
| -98 | `ERR_TIMER_LIMIT` | A new name, and the plugin holds as many timers as the site's `max_per_plugin` (default 10,000); replacing a timer it holds is never refused for this | Cancel timers it no longer needs, or ask the operator to raise the limit |

## Group Errors

Returned by the `trovato:kernel/group-api` host functions (B298c).

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -110 | `ERR_GROUP_INVALID` | The group id is not a uuid, the request is not a valid relationship, or a role or user name is unknown | Fix the request |
| -111 | `ERR_GROUP_NOT_FOUND` | The group, item or user does not exist, or the id is not a group | Check the id |
| -112 | `ERR_GROUP_DENIED` | The acting user may not do that in this group | Show the user why, or hide the control |
| -113 | `ERR_GROUP_CONFLICT` | The join policy or the membership's state does not allow it: a closed group, a request already waiting, an invitation that expired, nothing to answer. From `save-group-type`: the name is taken, by a network type, or, for a site's new type, by a shipped item type | Re read the membership and offer the action that fits; for a group type, choose another machine name |
| -114 | `ERR_GROUP_LIMIT` | The group is at its `max_members` | Tell the user the group is full |

## Message Errors

Returned by `host::message_send` (`trovato:kernel/message`, B318). A refusal
means nothing was queued.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -130 | `ERR_MESSAGE_NOT_CONFIGURED` | No message provider is configured (`SLOT_MESSAGE_SEND` is `builtin`) | Tell the operator; do not retry |
| -131 | `ERR_MESSAGE_INVALID_RECIPIENT` | The recipient does not normalise to E.164 (a leading `+` or `00`, then 7 to 15 digits) | Ask for the number with its country code |
| -132 | `ERR_MESSAGE_INVALID_BODY` | The body is empty, or over 1600 characters | Shorten it |
| -133 | `ERR_MESSAGE_DAILY_LIMIT` | The site's daily cap (`MESSAGE_DAILY_LIMIT`, default 200) is reached | Stop sending until tomorrow, or ask the operator to raise it |
| -134 | `ERR_MESSAGE_RECIPIENT_LIMIT` | The recipient's hourly cap (`MESSAGE_RECIPIENT_HOURLY_LIMIT`, default 5) is reached | Wait; do not retry in a loop |
| -135 | `ERR_MESSAGE_QUEUE_FAILED` | The message could not be stored | Retry later |

## Document Conversion Errors

Returned by `host::convert_file` (`trovato:kernel/doc-convert` `convert-file`, B297c). The WIT contract names each by a short code.

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -120 | `ERR_DOC_NOT_FOUND` (`not-found`) | No such file, the id is not a uuid, or its bytes are gone from storage | Check the id |
| -121 | `ERR_DOC_TOO_LARGE` (`too-large`) | Over the site's `max_input_bytes` or `max_pages`, a ZIP bomb, or a result larger than the output buffer | Ask for a smaller document |
| -122 | `ERR_DOC_NEEDS_OCR` (`needs-ocr`) | A PDF with no text layer; not a failure of the file | Offer OCR elsewhere, or keep the file as it is |
| -123 | `ERR_DOC_MALFORMED` (`malformed`) | Not a valid document of its kind, or the converter failed on it | Tell the user the file is damaged |
| -124 | `ERR_DOC_UNSUPPORTED` (`unsupported`) | A file type the converter does not handle | Convert only DOCX, ODT, PDF and plain text |
| -125 | `ERR_DOC_TIMED_OUT` (`timed-out`) | The conversion passed the site's `time_limit_secs` and was abandoned | Try a smaller document |
| -126 | `ERR_DOC_DENIED` (`denied`) | The acting user may not view the file, or a background call from a plugin without `item_background` | Check access, or declare `item_background` |

## User Directory Errors

Returned by `host::load_users`, `host::find_user_by_name` and
`host::find_users_by_name_prefix` (`trovato:kernel/user-api` `load-users`,
`find-user-by-name` and `find-users-by-name-prefix`; the first added by B73,
the other two by B179).

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -73 | `ERR_USER_DIRECTORY_DENIED` | The plugin does not declare `user_directory = true` under `[capabilities]` | Declare it, if the plugin needs to read about users it is not serving |
| -74 | `ERR_USER_IDS_INVALID` | An id is not a user id (a UUID) | Pass user ids as the kernel gave them |
| -75 | `ERR_USER_IDS_TOO_MANY` | More than 100 ids in one call | Split the batch |
| -76 | `ERR_USER_NAME_INVALID` | `find-user-by-name`'s name was empty or longer than 255 characters | Pass a name within that range |
| -77 | `ERR_USER_NAME_PREFIX_INVALID` | `find-users-by-name-prefix`'s prefix was empty or longer than 255 characters | Pass a prefix within that range |

## Mail to Member and Address Errors

Returned by `host::mail_send_to_user` (`trovato:kernel/mail` `send-to-user`,
added by B73) and `host::mail_send_to_address` (`send-to-address`, added by
B483), besides the `ERR_MAIL_*` codes `mail_send_to_site_contacts`
returns for a malformed message (-52), no SMTP host (-50), a failed delivery
(-54) and a spent bucket (-55).

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -56 | `ERR_MAIL_USERS_DENIED` | The plugin does not declare `mail_users = true` under `[capabilities]` | Declare it, if the plugin needs to mail members |
| -57 | `ERR_MAIL_RECIPIENT_UNAVAILABLE` | No such user, the user is blocked, or the user has no address (one code for all three) | Do not retry |
| -58 | `ERR_MAIL_OPTED_OUT` | The member unsubscribed from this plugin's mail, or wants no notifications by mail at all | Do not retry; the member can change both on their account page |
| -59 | `ERR_MAIL_ADDRESS_DENIED` | `send-to-address` without both grants: the `mail_addresses = true` capability and the operator's `PLUGIN_MAIL_ADDRESS_ALLOW` (one code for both) | Declare the capability and ask the operator to name the plugin |
| -66 | `ERR_MAIL_ADDRESS_INVALID` | The address is not exactly one plain mailbox (display name, list, control character, over 254 bytes, or not an address) | Fix the address; do not retry unchanged |

## Queue API Errors

`queue.push` (byte-identical, unchanged) returns `-1` memory missing, `-2`/`-3`
parameter read, `-4` malformed payload JSON, `-5` DB insert failed. The additive
`queue.enqueue` (P11d / D-48, carries `priority`/`delay`) adds:

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -34 | `ERR_QUEUE_INVALID_PAYLOAD` | `enqueue` or `push-to` payload was not valid JSON | Serialize a valid JSON value |
| -35 | `ERR_QUEUE_INVALID_OPTS` | `enqueue` opts were not a valid `{priority?, delay?}` object | Build opts with `QueueOptions` |
| -36 | `ERR_QUEUE_INSERT_FAILED` | `enqueue` or `push-to` DB insert failed | Transient — the job was not enqueued; retry |
| -42 | `ERR_QUEUE_PUSH_REFUSED` | `push-to` refused: the owner is not loaded, does not declare the queue, or does not list the caller in `shared_with` (added by B81a) | Ask the owner to list your plugin; nothing was stored |

See [`plugin-queue.md`](plugin-queue.md) for queue semantics (at-least-once delivery, backoff, dead-lettering).

## SDK-Side Errors

These are produced by SDK wrapper functions before/after the WASM boundary:

| Code | Constant | Meaning | Recovery |
|------|----------|---------|----------|
| -100 | `ERR_SDK_SERIALIZE` | JSON serialization failed before calling host | Plugin code bug — check serde derives |
| -101 | `ERR_SDK_UTF8` | UTF-8 decoding of response buffer failed | Kernel bug — file issue |
| -102 | `ERR_SDK_DESERIALIZE` | Response JSON deserialization failed | SDK version mismatch or kernel bug |
| -103 | `ERR_SDK_OUTPUT_BUFFER_EXCEEDED` | Result exceeded 256KB buffer limit | Add LIMIT to queries or paginate |

## Handling Errors in Plugins

```rust
use trovato_sdk::host::{query, log};
use trovato_sdk::host_errors;

let conferences = json!({
    "base_table": "item",
    "item_type": "conference",
    "sorts": [{"field": "created", "direction": "desc"}]
});
match query(&conferences, &json!({"per_page": 100})) {
    Ok(page) => {
        // page.items: what the viewer may see, each with its url
    }
    Err(host_errors::ERR_QUERY_BOUND) => {
        // Past a bound (100 rows a page, 32 filters, ...): page or narrow it
        log("warn", "my_plugin", "query past a bound");
    }
    Err(host_errors::ERR_QUERY_INVALID) => {
        // The definition was refused — log and return gracefully
        log("error", "my_plugin", "query definition refused");
    }
    Err(code) => {
        // Unknown error — log the code for debugging
        log("error", "my_plugin", &format!("host error: {code}"));
    }
}
```

### Best Practice

- Always match specific error codes you can handle, then fall through to a generic log
- Never panic on host errors — panics crash the WASM instance and disable the plugin
- Use `log()` to send errors to the kernel's tracing system for debugging
- For database queries, always use LIMIT to stay within the 256KB buffer
