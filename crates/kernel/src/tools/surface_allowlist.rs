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

/// A state changing handler outside `/api/` that is not performed through
/// `tools::invoke`: `(method, path, reason)` (B419h). The coverage guard
/// (`tests/tools_coverage_test.rs`) fails on a handler that is neither on the
/// invoker, here, nor on its checked in `pending` count. Keep it short: a
/// handler belongs here only when no signed in person is acting on site data.
pub const ROUTES_ALLOWED: &[(&str, &str, &str)] = &[
    (
        "POST",
        "/user/login",
        "sign in: nobody is signed in yet, so there is no principal to invoke as",
    ),
    (
        "POST",
        "/user/login/json",
        "sign in: nobody is signed in yet, so there is no principal to invoke as",
    ),
    (
        "POST",
        "/user/logout",
        "sign out: ends the session, changes no site data",
    ),
    (
        "POST",
        "/admin/appearance/preview",
        "theme preview: keeps unsaved settings in the session alone, changes no site data",
    ),
    (
        "POST",
        "/admin/content/media/bulk",
        "media bulk delete confirmation: shows the ticked rows and who uses them; the delete is the next post, through media_delete",
    ),
    (
        "POST",
        "/user/register",
        "sign up by a visitor: no principal exists yet; the account is made by the registration flow",
    ),
    (
        "POST",
        "/user/register/json",
        "sign up by a visitor: no principal exists yet; the account is made by the registration flow",
    ),
    (
        "POST",
        "/user/password-reset",
        "password reset request by a visitor who is not signed in",
    ),
    (
        "POST",
        "/user/password-reset/{token}",
        "password reset by a mailed token, not by a session",
    ),
    (
        "POST",
        "/user/recover",
        "account recovery by a visitor who cannot sign in",
    ),
    (
        "POST",
        "/user/recover/choose",
        "account recovery by a visitor who cannot sign in",
    ),
    (
        "POST",
        "/user/recover/reset",
        "account recovery by a visitor who cannot sign in",
    ),
    (
        "POST",
        "/user/recover/start",
        "account recovery by a visitor who cannot sign in",
    ),
    (
        "POST",
        "/user/recover/verify",
        "account recovery by a visitor who cannot sign in",
    ),
    (
        "POST",
        "/user/login/verify",
        "sign in: takes the second factor's code before a session exists, which no tool may take or record",
    ),
    (
        "POST",
        "/user/webauthn/login/start",
        "WebAuthn sign in ceremony: the browser and the authenticator, before a session exists",
    ),
    (
        "POST",
        "/user/webauthn/login/finish",
        "WebAuthn sign in ceremony: the browser and the authenticator, before a session exists",
    ),
    (
        "POST",
        "/user/webauthn/proof/start",
        "WebAuthn ceremony: the challenge for a passkey that proves the account is its owner's, answered by the authenticator; it changes no site data",
    ),
    (
        "POST",
        "/user/webauthn/register/start",
        "WebAuthn registration ceremony: a challenge answered by the authenticator",
    ),
    (
        "POST",
        "/user/webauthn/register/finish",
        "WebAuthn registration ceremony: a challenge answered by the authenticator",
    ),
    (
        "POST",
        "/user/two-factor/setup",
        "a person's own second factor: a tool is what a token or an assistant can call, and neither may handle the secret this answers with",
    ),
    (
        "POST",
        "/user/two-factor/confirm",
        "a person's own second factor: proved by a code from their app and answered with recovery codes, which no tool may take, return or record",
    ),
    (
        "POST",
        "/user/two-factor/remove",
        "a person's own second factor: only a current code or a recovery code removes it, which no tool may take or record",
    ),
    (
        "POST",
        "/install/admin",
        "the installer: runs before any account or tool exists",
    ),
    (
        "POST",
        "/install/site",
        "the installer: runs before any account or tool exists",
    ),
    (
        "POST",
        "/oauth/authorize",
        "a person's consent to an OAuth client: a tool is what a token can call, and no token may let another program in",
    ),
    (
        "POST",
        "/oauth/register",
        "OAuth endpoint: a client introduces itself, before it has any credential a tool call could carry",
    ),
    (
        "POST",
        "/oauth/token",
        "OAuth endpoint: authenticated by the client and grant, not by a session",
    ),
    (
        "POST",
        "/oauth/revoke",
        "OAuth endpoint: authenticated by the client and grant, not by a session",
    ),
    (
        "POST",
        "/system/ajax",
        "form plumbing: re-renders a form for a plugin's ajax callback and saves nothing",
    ),
    (
        "POST",
        "/admin/content/stages/{stage}/confirm",
        "the confirm step of a stage publish: reads the review again and saves nothing; the publish it leads to goes through stage_publish",
    ),
    (
        "POST",
        "/admin/stage/switch",
        "session plumbing: which stage this session views, not site data",
    ),
    (
        "POST",
        "/admin/stage/select",
        "session plumbing: the stage indicator's form for which stage this session works in, not site data",
    ),
    (
        "POST",
        "/admin/preferences/nav",
        "the signed in person's own admin menu open state (a per user display preference, not site content)",
    ),
    (
        "POST",
        "/cron/{key}",
        "machine trigger of the scheduler, authenticated by its key, not by a person",
    ),
    (
        "POST",
        "/cron/status",
        "machine trigger of the scheduler, authenticated by its key, not by a person",
    ),
    (
        "POST",
        "/mail/webhook/mailgun",
        "inbound webhook, authenticated by the provider's signature, not by a person",
    ),
    (
        "POST",
        "/_in/{endpoint_id}",
        "inbound provider event, authenticated by the endpoint's scheme, not by a person",
    ),
    (
        "ANY",
        "/{plugin page route}",
        "a plugin's own page route (tap_page): its writes go through the host functions the manifest declares; plugins calling tools is out of scope here",
    ),
];
