//! The JSON routes under `/api/` that are not adapters over a tool (B419d).
//!
//! Every kernel route under `/api/` is an adapter, declared with
//! `ApiRoutes::tool`, except these (and the routes the guard still lists as pending). The router guard
//! (`tests/tools_surface_guard_test.rs`) fails on a route that is in neither
//! place, so a new JSON route is a tool or a reviewed entry here, each with a
//! one line reason.

/// A route that is a surface in its own right, not an operation: `(method,
/// path, reason)`. Paths are the served ones, `{param}` as declared.
pub const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "GET",
        "/api/v1/openapi.json",
        "the API document itself, generated from the registry and the plugin routes; it is the description of the tools, not a tool",
    ),
    (
        "POST",
        "/api/v1/chat",
        "a token stream (server-sent events) for the public chatbot, a transport that has no single output to describe",
    ),
    (
        "GET",
        "/api/v1/assistant/{conversation_id}",
        "the Assistant conversation transport: a surface that itself calls tools through the invoker",
    ),
    (
        "POST",
        "/api/v1/assistant/{conversation_id}/message",
        "the Assistant conversation transport: a surface that itself calls tools through the invoker",
    ),
    (
        "POST",
        "/api/v1/assistant/{conversation_id}/proposals/{proposal_id}/apply",
        "the Assistant conversation transport: applies a stored proposal as the person, through the proposals path",
    ),
    (
        "POST",
        "/api/v1/assistant/{conversation_id}/proposals/{proposal_id}/discard",
        "the Assistant conversation transport: rejects a stored proposal",
    ),
    (
        "POST",
        "/api/v1/assistant/{conversation_id}/reset",
        "the Assistant conversation transport: clears the conversation, which is not a site operation",
    ),
    (
        "GET",
        "/api/v1/tools",
        "the generic tools endpoint: the registry itself, listed for the caller, which is the tool surface rather than one operation",
    ),
    (
        "GET",
        "/api/v1/tools/{name}",
        "the generic tools endpoint: describes one registered tool",
    ),
    (
        "POST",
        "/api/v1/tools/{name}",
        "the generic tools endpoint: calls any registered tool through the invoker, the adapter every named route specialises",
    ),
    (
        "GET",
        "/api/v1/votes/{kind}/{target_type}/{target_id}",
        "the caller's own vote and the public aggregates of one target, answered per vote kind with that kind's own permissions and visibility, not a site operation an assistant plans with",
    ),
    (
        "PUT",
        "/api/v1/votes/{kind}/{target_type}/{target_id}",
        "casts or changes the caller's own vote; a personal reaction authorised by the vote kind's permission, rate limited per user, which an assistant must not cast on someone's behalf",
    ),
    (
        "DELETE",
        "/api/v1/votes/{kind}/{target_type}/{target_id}",
        "retracts the caller's own vote; a personal reaction, see the PUT entry",
    ),
];
