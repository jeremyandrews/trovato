//! Scolta AI search endpoints.
//!
//! `POST /api/v1/search/expand` — AI query expansion (returns alternative terms).
//! `POST /api/v1/search/summarize`: AI summary of search results (plain JSON).
//! `POST /api/v1/search/followup`: follow-up conversation (plain JSON).
//!
//! All endpoints ask for the `use ai` permission. Provider calls use the
//! configured Chat provider.
//!
//! Each one first reads its stage switch from the search settings
//! ([`SearchSettings`]) and answers 404 when the stage is off, before any cache
//! or provider work, so switching a stage off stops the spending and not just
//! the stock page's use of it. The follow-up endpoint also enforces the turn cap
//! there.
//!
//! **The server builds its own prompt from the content.** The browser supplies the
//! visitor's query and, on follow-up, the conversation so far (earlier assistant
//! turns cannot be verified, so they are only size bounded). The content of the
//! search results never comes from it: `summarize` and `followup` take `results: [{ "url": ... }]`,
//! resolve each URL to an item on the Live stage and check item and field access for the
//! calling viewer, so a caller gets context built only from what they may see,
//! not from an item that is unpublished, on a stage they cannot reach, or
//! carrying a field their role cannot view. Every request is bounded: a 64 KiB
//! body limit on all three routes, [`crate::search::MAX_QUERY_LENGTH`] on the
//! query, [`SearchSettings::ai_summary_top_n`] results, each item's text cut to
//! [`SearchSettings::ai_summary_max_chars`], and the turn cap on follow-up.

use std::collections::{HashMap, hash_map::Entry};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::ItemService;
use crate::content::page_meta::{text_of, truncate_on_word};
use crate::error::AppError;
use crate::models::{Item, SiteConfig, UrlAlias};
use crate::search::analytics::Counter;
use crate::search::{MAX_QUERY_LENGTH, SearchSettings, normalize_query, prompts};
use crate::services::ai_provider::{
    AiCallError, AiCaller, AiOperationType, AiProviderService, ChatRequest, ResolvedProvider,
};
use crate::state::AppState;
use crate::tap::UserContext;

/// The three endpoints take a query and a short list of result URLs; this is a
/// generous ceiling for that, not a target. Nothing a legitimate client sends
/// is anywhere close to it; it exists so a request body is never the unbounded
/// thing a prompt is built from.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Build the Scolta search API router.
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    use axum::extract::DefaultBodyLimit;
    use axum::http::Method;
    use axum::routing::post;

    super::api::ApiRoutes::new("search")
        .route(
            Method::POST,
            "/search/expand",
            post(expand_query).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
            doc("AI query expansion — returns alternative search terms"),
        )
        .route(
            Method::POST,
            "/search/summarize",
            post(summarize).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
            doc("AI summary of search results, built from the results' own content"),
        )
        .route(
            Method::POST,
            "/search/followup",
            post(followup).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
            doc("Follow-up conversation about search results"),
        )
}

// ============================================================================
// Request/response types
// ============================================================================

/// Request for query expansion.
#[derive(Debug, Deserialize)]
struct ExpandRequest {
    query: String,
}

/// Response for query expansion.
#[derive(Debug, Serialize)]
struct ExpandResponse {
    terms: Vec<String>,
    expand_primary_weight: f64,
}

impl ExpandResponse {
    fn new(terms: Vec<String>) -> Self {
        Self {
            terms,
            expand_primary_weight: EXPAND_PRIMARY_WEIGHT,
        }
    }
}

/// How much the original query's results count against the expansion's: the
/// canonical bundle's `expand_primary_weight` (its server default is 0.5).
const EXPAND_PRIMARY_WEIGHT: f64 = 0.5;

/// Request for AI summary.
///
/// No prompt text travels in this body: `results` names the search results the
/// summary is about, by URL, and the server resolves and reads them itself
/// ([`build_results_context`]). `deny_unknown_fields` so an old client sending
/// `excerpts` (free text the server once trusted) gets a 400. `context`, the
/// canonical bundle's field, is accepted and never trusted.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SummarizeRequest {
    query: String,
    #[serde(default)]
    results: Vec<ResultRef>,
    /// The excerpts the Scolta bundle builds in the browser. Never read as
    /// prompt text: only the result URLs it names are used, and only when
    /// `results` is empty ([`urls_in_context`]).
    #[serde(default)]
    context: Option<String>,
}

/// Request for follow-up conversation.
///
/// `messages` is the conversation so far, oldest first; `results` is this
/// turn's search results, by URL, the same as [`SummarizeRequest::results`].
/// The fork sends `results`; the canonical bundle sends only `messages`, with
/// its excerpts inside the user turns, which [`strip_browser_context`] takes
/// out again.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowupRequest {
    messages: Vec<Message>,
    #[serde(default)]
    results: Vec<ResultRef>,
}

/// One search result, named only by the URL the server resolves it from.
///
/// Public so an integration test can build a [`build_results_context`] call
/// directly, the way it builds the request body for the real endpoint.
#[derive(Debug, Deserialize)]
pub struct ResultRef {
    pub url: String,
}

/// A conversation message. `role` must be `user` or `assistant`
/// (case-insensitively); anything else is refused rather than forwarded.
#[derive(Debug, Deserialize)]
struct Message {
    role: String,
    content: String,
}

// ============================================================================
// Handlers
// ============================================================================

/// Expand a search query into alternative terms via AI.
///
/// No CSRF required — this is a read-only search enhancement, not a
/// state-changing operation. scolta.js calls this from the client.
///
/// Expansions are cached. `docs/design/search-architecture.md` specified a cache
/// and none was built, so every call — including the same query typed twice —
/// spent provider tokens.
async fn expand_query(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<ExpandRequest>,
) -> Response {
    let response = expand_inner(state, session, &body).await;
    degrade_for_bundle(&headers, response, Stage::Expand { query: body.query })
}

async fn expand_inner(state: AppState, session: Session, body: &ExpandRequest) -> Response {
    let settings = SearchSettings::load(state.db(), state.cache()).await;
    if !settings.expand {
        return stage_off("Query expansion");
    }
    let (_viewer, caller) = match ai_caller(&state, &session).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    if body.query.trim().is_empty() {
        return AppError::bad_request("Query cannot be empty").into_response();
    }
    if let Some(refusal) = query_too_long(&body.query) {
        return refusal;
    }

    // Everything the prompt is built from, so a site rename or a provider change
    // cannot serve an expansion produced under the old one.
    let site_name = SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());
    let site_slogan = SiteConfig::site_slogan_here(state.db())
        .await
        .unwrap_or_default();

    let ttl = state.runtime().search_expand_cache_ttl;
    let cache_key = expansion_cache_key(&body.query, &site_name, &site_slogan);
    // One blog's searches never warm another's cache (hosted tenancy part 6):
    // a hit would tell a visitor what another blog's visitors searched for.
    // Unchanged outside a `host` scope.
    let cache_key = match crate::tenant_scope::tenant() {
        Some(tenant) => format!("{cache_key}:{tenant}"),
        None => cache_key,
    };

    if ttl > 0
        && let Some(cached) = state.cache().get(&cache_key).await
        && let Ok(terms) = serde_json::from_str::<Vec<String>>(&cached)
    {
        state
            .search()
            .analytics()
            .count(&settings, Counter::ExpansionHit);
        return Json(ExpandResponse::new(terms)).into_response();
    }
    state
        .search()
        .analytics()
        .count(&settings, Counter::ExpansionMiss);

    // Resolve AI provider
    let ai_providers = state.ai_providers();
    let Ok(Some(resolved)) = ai_providers
        .resolve_provider(AiOperationType::Chat, None)
        .await
    else {
        return AppError::service_unavailable("AI", "AI provider not configured").into_response();
    };

    // Build the expand prompt from the same values the cache key covers.
    let system_prompt = prompts::resolve(prompts::EXPAND_QUERY, &site_name, &site_slogan);

    // Make the AI request
    let content = match complete(
        ai_providers,
        &resolved,
        &caller,
        &system_prompt,
        &body.query,
    )
    .await
    {
        Ok(content) => content,
        Err(refusal) => return refusal,
    };

    // Parse the expansion terms from the AI response
    let terms: Vec<String> = serde_json::from_str(&content)
        .or_else(|_| {
            // Try to extract JSON array from markdown-wrapped response
            let trimmed = content.trim();
            let json_str = if trimmed.contains("```") {
                trimmed
                    .split("```")
                    .nth(1)
                    .and_then(|s| s.strip_prefix("json"))
                    .unwrap_or(trimmed)
                    .trim()
            } else {
                trimmed
            };
            serde_json::from_str(json_str)
        })
        .unwrap_or_default();

    // An empty list is a parse failure, not an answer worth remembering for a
    // month: cache only a real expansion.
    if ttl > 0 && !terms.is_empty() {
        match serde_json::to_string(&terms) {
            Ok(payload) => {
                state
                    .cache()
                    .set(&cache_key, &payload, ttl, &[EXPANSION_CACHE_TAG])
                    .await;
            }
            Err(e) => tracing::warn!(error = %e, "failed to serialize expansion for cache"),
        }
    }

    Json(ExpandResponse::new(terms)).into_response()
}

/// Cache tag for every stored query expansion, so the set can be dropped at once
/// when the prompt changes.
pub const EXPANSION_CACHE_TAG: &str = "search_expand";

/// Cache key for one query's expansion.
///
/// The query is normalized — trimmed, lowercased, internal whitespace collapsed —
/// so "  Rust   Async " and "rust async" are one entry rather than two. The site
/// name and slogan are part of the key because the prompt is built from them: a
/// renamed site must not be served expansions produced under its old name.
///
/// Hashed rather than interpolated: a query is arbitrary user text, and a cache
/// key is a Redis key.
///
/// Public because the key shape is the cache's contract: it is what an operator
/// inspecting or evicting entries needs, and what a test seeds.
pub fn expansion_cache_key(query: &str, site_name: &str, site_slogan: &str) -> String {
    use sha2::{Digest, Sha256};

    let normalized = normalize_query(query);
    let mut hasher = Sha256::new();
    // Length-prefixed so no two different triples can hash the same bytes.
    for part in [normalized.as_str(), site_name, site_slogan] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }

    format!("{EXPANSION_CACHE_TAG}:{:x}", hasher.finalize())
}

/// Summarize search results via AI.
///
/// No CSRF required: read-only search enhancement. Takes result URLs, not
/// text: see the module documentation.
async fn summarize(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    body: Result<Json<SummarizeRequest>, JsonRejection>,
) -> Response {
    let response = summarize_inner(state, session, body).await;
    degrade_for_bundle(&headers, response, Stage::Summarize)
}

async fn summarize_inner(
    state: AppState,
    session: Session,
    body: Result<Json<SummarizeRequest>, JsonRejection>,
) -> Response {
    let settings = SearchSettings::load(state.db(), state.cache()).await;
    if !settings.summarize {
        return stage_off("The search summary");
    }
    let (viewer, caller) = match ai_caller(&state, &session).await {
        Ok(v) => v,
        Err(refusal) => return refusal,
    };
    let body = match body {
        Ok(Json(value)) => value,
        Err(e) => return json_refusal(e),
    };

    if body.query.trim().is_empty() {
        return AppError::bad_request("Query cannot be empty").into_response();
    }
    if let Some(refusal) = query_too_long(&body.query) {
        return refusal;
    }

    let mut refs = body.results;
    if refs.is_empty()
        && let Some(context) = &body.context
    {
        refs = urls_in_context(context, settings.ai_summary_top_n as usize);
    }
    let context_text =
        match build_results_context(state.db(), state.items(), &viewer, &settings, &refs).await {
            Ok(text) => text,
            Err(e) => return e.into_response(),
        };

    if context_text.is_empty() {
        // Nothing the caller named resolved to anything they may see: answer
        // with an empty summary rather than ask the provider to summarize
        // nothing.
        return Json(serde_json::json!({ "summary": "" })).into_response();
    }

    let user_prompt = format!(
        "Search query: {}\n\nSearch result excerpts:\n{}",
        body.query, context_text
    );

    json_ai_response(&state, &caller, prompts::SUMMARIZE, &user_prompt).await
}

/// Handle follow-up conversation via AI.
///
/// No CSRF required: read-only search enhancement. Takes result URLs, not
/// text, exactly as `summarize` does: see the module documentation.
async fn followup(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    body: Result<Json<FollowupRequest>, JsonRejection>,
) -> Response {
    let response = followup_inner(state, session, body).await;
    degrade_for_bundle(&headers, response, Stage::Followup)
}

async fn followup_inner(
    state: AppState,
    session: Session,
    body: Result<Json<FollowupRequest>, JsonRejection>,
) -> Response {
    let settings = SearchSettings::load(state.db(), state.cache()).await;
    if !settings.followup {
        return stage_off("Follow-up");
    }
    let (viewer, caller) = match ai_caller(&state, &session).await {
        Ok(v) => v,
        Err(refusal) => return refusal,
    };
    let mut body = match body {
        Ok(Json(value)) => value,
        Err(e) => return json_refusal(e),
    };
    // A role outside the two the prompt is built from is refused outright,
    // rather than let through uncounted: that is how an unbounded number of
    // turns under a role like "human" used to slip past the cap below.
    if let Some(bad) = body
        .messages
        .iter()
        .find(|m| !is_user_role(&m.role) && !is_assistant_role(&m.role))
    {
        return AppError::bad_request(format!(
            "Message role must be \"user\" or \"assistant\", got \"{}\"",
            bad.role
        ))
        .into_response();
    }

    // The opening question plus `max_followups` follow-ups.
    let user_turns = body
        .messages
        .iter()
        .filter(|m| is_user_role(&m.role))
        .count();
    if user_turns > settings.max_followups as usize + 1 {
        return AppError::bad_request(format!(
            "A conversation may hold at most {} follow-up questions",
            settings.max_followups
        ))
        .into_response();
    }

    // The canonical bundle carries its excerpts inside the user turns. Take
    // them out, keeping the URLs they name (newest turn first, so the current
    // question's own results are not crowded out by the opening ones), before
    // the last turn is checked or anything is sent: the prompt's search
    // context is built here, from access checked items, never from what the
    // browser pasted. A request that names `results` itself is the fork's or
    // an API client's, and its words are left whole.
    if body.results.is_empty() {
        let limit = settings.ai_summary_top_n as usize;
        let mut named = Vec::new();
        for m in body
            .messages
            .iter_mut()
            .rev()
            .filter(|m| is_user_role(&m.role))
        {
            strip_browser_context(&mut m.content, &mut named, limit);
        }
        body.results = named;
    }

    // The newest turn must be the visitor's follow-up question: a request
    // with no question, or one ending on an assistant turn, would spend a
    // provider call on nothing the length bound could check. The same length
    // bound `/api/v1/search`, `expand` and `summarize` hold a query to applies
    // to it.
    let Some(last) = body.messages.last().filter(|m| is_user_role(&m.role)) else {
        return AppError::bad_request("A follow-up must end with a question").into_response();
    };
    if last.content.trim().is_empty() {
        return AppError::bad_request("A follow-up must end with a question").into_response();
    }
    if let Some(refusal) = query_too_long(&last.content) {
        return refusal;
    }

    let mut user_prompt = conversation_text(&body.messages, &settings);
    // The follow-ups still allowed after this one; the opening question is
    // not a follow-up.
    let remaining = (settings.max_followups as usize + 1).saturating_sub(user_turns);

    let results_context =
        match build_results_context(state.db(), state.items(), &viewer, &settings, &body.results)
            .await
        {
            Ok(text) => text,
            Err(e) => return e.into_response(),
        };
    if !results_context.is_empty() {
        user_prompt.push_str(&format!(
            "\n\nAdditional search results for this follow-up:\n{results_context}",
        ));
    }

    let response = json_ai_response_with_key(
        &state,
        &caller,
        prompts::FOLLOW_UP,
        &user_prompt,
        "response",
        Some(("remaining", remaining)),
    )
    .await;

    // Classify the follow-up off the request path: queued, never awaited.
    if response.status().is_success()
        && settings.sentiment_enabled
        && settings.analytics_enabled
        && let Some((question, previous_answer)) = last_exchange(&body)
    {
        state.sentiment().submit(question, previous_answer);
    }

    response
}

// ============================================================================
// The Scolta bundle contract
// ============================================================================

/// The user turn's marker before the excerpts the bundle builds in the browser.
const BUNDLE_EXCERPTS_MARKER: &str = "\n\nSearch result excerpts:\n";
/// The marker before the extra results a bundle follow-up appends.
const BUNDLE_EXTRA_MARKER: &str = "\n\nAdditional search results for this follow-up:\n";

/// Result URLs named in browser built excerpts, as [`ResultRef`]s.
///
/// The bundle puts each result's URL alone on a line of its context. Only
/// the path of such a line is kept; the server resolves it and checks access
/// itself, so the browser's text never reaches a prompt, only a reference
/// that [`build_results_context`] verifies and bounds by `ai_summary_top_n`.
fn urls_in_context(context: &str, limit: usize) -> Vec<ResultRef> {
    let mut out = Vec::new();
    collect_urls(context, &mut out, limit);
    out
}

/// Append the distinct paths `context` names to `out`, stopping once `out`
/// holds `limit`, so a long context costs no more than the quota.
fn collect_urls(context: &str, out: &mut Vec<ResultRef>, limit: usize) {
    for line in context.lines() {
        if out.len() >= limit {
            return;
        }
        let line = line.trim();
        let path = if let Some(rest) = line
            .strip_prefix("https://")
            .or_else(|| line.strip_prefix("http://"))
        {
            rest.find('/').map(|i| &rest[i..])
        } else if line.starts_with('/') {
            Some(line)
        } else {
            None
        };
        let Some(path) = path else { continue };
        if path.contains(char::is_whitespace) {
            continue;
        }
        let path = path.split(['?', '#']).next().unwrap_or(path);
        if path.len() > 2048 || out.iter().any(|r| r.url == path) {
            continue;
        }
        out.push(ResultRef {
            url: path.to_string(),
        });
    }
}

/// Cut the browser built excerpts out of a user turn, adding the result URLs
/// they named to `named` (up to `limit`). What is left is the visitor's own
/// words.
fn strip_browser_context(content: &mut String, named: &mut Vec<ResultRef>, limit: usize) {
    let Some(at) = [BUNDLE_EXCERPTS_MARKER, BUNDLE_EXTRA_MARKER]
        .iter()
        .filter_map(|m| content.find(m))
        .min()
    else {
        return;
    };
    collect_urls(&content[at..], named, limit);
    content.truncate(at);
}

/// Which stage a response belongs to, for the degraded answer.
enum Stage {
    Expand { query: String },
    Summarize,
    Followup,
}

/// Whether the request is a browser `fetch`, which is what the Scolta bundle
/// makes. A browser always sends `Sec-Fetch-Dest: empty` for `fetch` and
/// XHR; a script or other API client does not, and keeps the status codes.
fn from_browser_fetch(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-dest")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"empty"))
}

/// Turn a refusal into the bundle's `degraded` answer (HTTP 200) so search
/// carries on without the AI stage. A stage switched off (404), a permission
/// refusal (401, 403), a spent budget (429) and a provider failure (503) are
/// degraded; a malformed request (400) is not. A request that is not a browser
/// fetch gets the response unchanged.
fn degrade_for_bundle(headers: &HeaderMap, response: Response, stage: Stage) -> Response {
    if !from_browser_fetch(headers) {
        return response;
    }
    let reason = match response.status() {
        StatusCode::NOT_FOUND => "disabled",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "permission_denied",
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        StatusCode::SERVICE_UNAVAILABLE => "ai_error",
        _ => return response,
    };
    degraded_answer(stage, reason)
}

/// The bundle's degraded body for `stage`, HTTP 200.
fn degraded_answer(stage: Stage, reason: &str) -> Response {
    let body = match stage {
        Stage::Expand { query } => serde_json::json!({
            "terms": [query],
            "expand_primary_weight": EXPAND_PRIMARY_WEIGHT,
            "degraded": true,
            "degraded_reason": reason,
        }),
        Stage::Summarize => serde_json::json!({
            "degraded": true,
            "degraded_reason": reason,
        }),
        Stage::Followup => serde_json::json!({
            "response": "",
            "remaining": 0,
            "degraded": true,
            "degraded_reason": reason,
        }),
    };
    Json(body).into_response()
}

/// The answer to a request the rate limit middleware turned away, which never
/// reaches the handlers above: the bundle's `rate_limited` degraded answer
/// when `request` is a browser fetch to one of the three AI endpoints, and the
/// ordinary 429 with `Retry-After` otherwise.
pub async fn rate_limited_response(request: axum::extract::Request, retry_after: u64) -> Response {
    let ordinary = || crate::middleware::rate_limit::rate_limit_response(retry_after);
    if request.method() != axum::http::Method::POST || !from_browser_fetch(request.headers()) {
        return ordinary();
    }
    let stage = match request.uri().path() {
        "/api/v1/search/summarize" => Stage::Summarize,
        "/api/v1/search/followup" => Stage::Followup,
        "/api/v1/search/expand" => {
            // The degraded expansion echoes the query, so the body is read
            // (under the route's own size cap) to name it.
            let Ok(bytes) = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES).await else {
                return ordinary();
            };
            match serde_json::from_slice::<ExpandRequest>(&bytes) {
                Ok(body) => Stage::Expand { query: body.query },
                Err(_) => return ordinary(),
            }
        }
        _ => return ordinary(),
    };
    degraded_answer(stage, "rate_limited")
}

// ============================================================================
// Helpers
// ============================================================================

/// The answer for a stage the search settings switched off: 404, with a short
/// JSON error, before any cache or provider work.
fn stage_off(stage: &str) -> Response {
    crate::error::AppError::with_status(
        StatusCode::NOT_FOUND,
        format!("{stage} is switched off on this site"),
    )
    .into_response()
}

/// A malformed request shape gets 400. Preserve the extractor's status for
/// unsupported media types and bodies over the route limit.
fn json_refusal(error: JsonRejection) -> Response {
    match error {
        JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => {
            AppError::bad_request(error.body_text()).into_response()
        }
        other => other.into_response(),
    }
}

/// Cut `s` to at most `max_chars` characters (not bytes, so a non-ASCII
/// visitor gets the whole allowance the setting names), on a word boundary.
fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        None => s.to_string(),
        Some((byte_limit, _)) => truncate_on_word(s, byte_limit),
    }
}

/// The conversation as prompt text. Each message is cut to
/// `ai_summary_max_chars`, and the messages after the opening one to
/// `max_followups` messages' worth between them: the opening message is always
/// kept, and when the rest exceeds what is left, the oldest of them go first.
/// Assistant turns are client supplied and cannot be verified; this bound is
/// what stops them growing the prompt.
fn conversation_text(messages: &[Message], settings: &SearchSettings) -> String {
    let max_chars = settings.ai_summary_max_chars as usize;
    let line = |m: &Message, limit: usize| {
        let role = if is_user_role(&m.role) {
            "user"
        } else {
            "assistant"
        };
        format!("{role}: {}", truncate_chars(&m.content, limit))
    };

    let Some((first, rest)) = messages.split_first() else {
        return String::new();
    };
    let mut remaining = settings.max_followups as usize * max_chars;
    let mut kept = Vec::new();
    for m in rest.iter().rev() {
        if remaining == 0 {
            break;
        }
        let text = line(m, max_chars.min(remaining));
        remaining = remaining.saturating_sub(text.chars().count());
        kept.push(text);
    }
    kept.push(line(first, max_chars));
    kept.reverse();
    kept.join("\n\n")
}

/// Whether a message role names the visitor's turn, case-insensitively.
fn is_user_role(role: &str) -> bool {
    role.eq_ignore_ascii_case("user")
}

/// Whether a message role names the assistant's turn, case-insensitively.
fn is_assistant_role(role: &str) -> bool {
    role.eq_ignore_ascii_case("assistant")
}

/// The visitor's newest message and the assistant answer before it.
///
/// The search context a follow-up carries travels in `results`, never inside
/// a message's `content`, so every message here is the visitor's or the
/// assistant's own words.
fn last_exchange(body: &FollowupRequest) -> Option<(&str, &str)> {
    let (last, earlier) = body.messages.split_last()?;
    if !is_user_role(&last.role) {
        return None;
    }
    let previous = earlier.iter().rev().find(|m| is_assistant_role(&m.role))?;
    Some((last.content.as_str(), previous.content.as_str()))
}

/// Extract the item id from a canonical result path.
fn item_path_id(path: &str) -> Option<Uuid> {
    Uuid::parse_str(path.strip_prefix("/item/")?).ok()
}

/// Collect a bounded prefix before parsing markup. The extra room lets fields
/// with markup and character references fill the visible character allowance.
fn item_context_text(title: &str, fields: &serde_json::Value, max_chars: usize) -> String {
    fn append(raw: &mut String, text: &str, limit: usize) {
        if raw.len() == limit {
            return;
        }
        if !raw.is_empty() {
            raw.push(' ');
        }
        let end = text.floor_char_boundary((limit - raw.len()).min(text.len()));
        raw.push_str(&text[..end]);
        if end < text.len() {
            // Finish this prefix even when its last character did not fit.
            while raw.len() < limit {
                raw.push(' ');
            }
        }
    }

    fn collect(raw: &mut String, field: &serde_json::Value, limit: usize) {
        use serde_json::Value;
        match field {
            Value::String(text) => append(raw, text, limit),
            Value::Object(object) => {
                for key in ["value", "summary"] {
                    if let Some(text) = object.get(key).and_then(Value::as_str) {
                        append(raw, text, limit);
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    if raw.len() == limit {
                        break;
                    }
                    collect(raw, value, limit);
                }
            }
            _ => {}
        }
    }

    let limit = max_chars.saturating_mul(16);
    let mut raw = String::new();
    append(&mut raw, title, limit);
    if let Some(fields) = fields.as_object() {
        for field in fields.values() {
            if raw.len() == limit {
                break;
            }
            collect(&mut raw, field, limit);
        }
    }
    truncate_chars(&text_of(&raw), max_chars)
}

/// Resolve a request's result URLs to items the viewer may see, and build the
/// AI context from them: title and visible-field text, one item per surviving
/// URL, in the order the request named them.
///
/// At most `ai_summary_top_n` URLs are looked at; each item's text is cut to
/// `ai_summary_max_chars`. A URL that does not resolve, or resolves to an item
/// the viewer may not view at all, is dropped silently; the caller gets
/// context built from whatever is left, including none of it.
///
/// Takes `pool` and `items` rather than the whole [`AppState`], the way
/// [`crate::services::ai_chat::ChatService::search_for_context`] takes its
/// `ItemService`: a test can hand this a service whose dispatcher loads
/// `trovato_field_access_ref`, to assert a denied field never reaches a
/// prompt, without a real field-access plugin wired into the whole app. `pub`
/// for exactly that: `search_ai_lockdown_test` calls it directly.
pub async fn build_results_context(
    pool: &sqlx::PgPool,
    items: &ItemService,
    viewer: &UserContext,
    settings: &SearchSettings,
    results: &[ResultRef],
) -> Result<String, AppError> {
    let top_n = settings.ai_summary_top_n as usize;
    let max_chars = settings.ai_summary_max_chars as usize;

    let results = &results[..results.len().min(top_n)];
    let paths: Vec<_> = results
        .iter()
        .map(|r| r.url.as_str())
        .filter(|path| item_path_id(path).is_none())
        .collect();
    let aliases: HashMap<_, _> = UrlAlias::live_sources(pool, &paths)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .collect();
    let mut urls = HashMap::new();
    let mut ids = Vec::new();
    for result in results {
        let id = item_path_id(&result.url).or_else(|| item_path_id(aliases.get(&result.url)?));
        if let Some(id) = id
            && let Entry::Vacant(entry) = urls.entry(id)
        {
            entry.insert(result.url.as_str());
            ids.push(id);
        }
    }
    let mut rows: HashMap<_, _> = Item::find_by_ids(pool, &ids)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let candidates = ids.iter().filter_map(|id| rows.remove(id)).collect();
    let visible = items
        .visible_context_items(candidates, viewer)
        .await
        .map_err(AppError::internal)?;

    Ok(visible
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let url = urls.get(&item.id).copied().unwrap_or_default();
            format!(
                "[{}] URL: {url}\n{}",
                i + 1,
                item_context_text(&item.title, &item.fields, max_chars)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

/// The refusal for a query longer than the kernel accepts anywhere, or `None`
/// when it is within bounds. The same bound `/api/v1/search` enforces
/// (`routes/search.rs`), applied here so a search prompt cannot be grown past
/// it by the one field the browser still supplies free text in.
fn query_too_long(query: &str) -> Option<Response> {
    (query.len() > MAX_QUERY_LENGTH).then(|| {
        AppError::bad_request(format!(
            "query exceeds maximum length of {MAX_QUERY_LENGTH} characters"
        ))
        .into_response()
    })
}

/// Return an AI response as JSON with `{ summary: "..." }`.
async fn json_ai_response(
    state: &AppState,
    caller: &AiCaller,
    prompt_template: &str,
    user_prompt: &str,
) -> Response {
    json_ai_response_with_key(state, caller, prompt_template, user_prompt, "summary", None).await
}

/// Return an AI response as JSON with a custom key.
async fn json_ai_response_with_key(
    state: &AppState,
    caller: &AiCaller,
    prompt_template: &str,
    user_prompt: &str,
    key: &str,
    extra: Option<(&str, usize)>,
) -> Response {
    let ai_providers = state.ai_providers();
    let Ok(Some(resolved)) = ai_providers
        .resolve_provider(AiOperationType::Chat, None)
        .await
    else {
        return AppError::service_unavailable("AI", "AI provider not configured").into_response();
    };

    let site_name = SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());
    let site_slogan = SiteConfig::site_slogan_here(state.db())
        .await
        .unwrap_or_default();
    let system_prompt = prompts::resolve(prompt_template, &site_name, &site_slogan);

    let content = match complete(ai_providers, &resolved, caller, &system_prompt, user_prompt).await
    {
        Ok(content) => content,
        Err(refusal) => return refusal,
    };

    let mut result = serde_json::Map::new();
    result.insert(key.to_string(), serde_json::Value::String(content));
    if let Some((name, value)) = extra {
        result.insert(name.to_string(), value.into());
    }
    Json(serde_json::Value::Object(result)).into_response()
}

/// The most tokens a search answer may use.
const SEARCH_MAX_TOKENS: u32 = 500;

/// What the usage log records the search endpoints' calls as.
pub(crate) const SEARCH_USAGE_SOURCE: &str = crate::services::ai_provider::KernelAiSource::Search
    .entry()
    .0;

/// Who an AI search call is made for, or the refusal for a visitor who may
/// not make one.
///
/// The three endpoints ask for `use ai`, as every other AI route does. A
/// default install grants it to every role that may search (migration
/// `20261130000001_grant_use_ai_to_searchers`), so an ordinary visitor still
/// gets expansion, summaries and follow-ups. A signed-in person's calls count
/// against their token budget; an anonymous visitor's against the site-level
/// anonymous cap.
async fn ai_caller(
    state: &AppState,
    session: &Session,
) -> Result<(UserContext, AiCaller), Response> {
    let viewer = crate::routes::item::get_user_context(session, state).await;
    if !viewer.can(USE_AI_PERMISSION) {
        return Err(super::helpers::refusal_for(
            &viewer,
            format!("Permission required: {USE_AI_PERMISSION}"),
        )
        .into_response());
    }
    let caller = if viewer.authenticated {
        AiCaller::user(viewer.id, SEARCH_USAGE_SOURCE)
    } else {
        AiCaller::anonymous(SEARCH_USAGE_SOURCE)
    };
    Ok((viewer, caller))
}

/// The permission the AI search endpoints ask for.
const USE_AI_PERMISSION: &str = "use ai";

/// Send one search prompt through the send path and return the answer's text,
/// or the response the endpoint answers with instead.
///
/// For the three endpoints. A spent budget is a 429; any other failure is
/// logged by the send path, the provider's own words included, and is a
/// generic 503.
async fn complete(
    ai_providers: &AiProviderService,
    resolved: &ResolvedProvider,
    caller: &AiCaller,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<String, Response> {
    send_prompt(ai_providers, resolved, caller, system_prompt, user_prompt)
        .await
        .map_err(|e| match e {
            AiCallError::BudgetExceeded => AppError::RateLimited {
                retry_after_secs: 3600,
                category: "token_budget".to_string(),
            }
            .into_response(),
            _ => AppError::service_unavailable("AI", e.user_message()).into_response(),
        })
}

/// Send one search prompt through the kernel's one send path, which checks the
/// base URL and the caller's budget, applies the configured timeout and the
/// chat breaker, and records the call's usage. For the endpoints and the
/// sentiment classifier.
pub(crate) async fn send_prompt(
    ai_providers: &AiProviderService,
    resolved: &ResolvedProvider,
    caller: &AiCaller,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<String, AiCallError> {
    let request = ChatRequest::system_and_user(system_prompt, user_prompt, SEARCH_MAX_TOKENS);
    match ai_providers.chat_once(resolved, caller, &request).await {
        Ok(completion) => Ok(completion.text.unwrap_or_default()),
        Err(e @ AiCallError::Disabled(_)) => Err(e),
        Err(e) => {
            tracing::warn!(error = %e, source = %caller.source, "AI search request failed");
            Err(e)
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::services::ai_provider::ProviderProtocol;

    #[test]
    fn context_parses_only_a_bounded_prefix_of_stored_markup() {
        let fields =
            serde_json::json!({"body": {"value": format!("<!--{}-->late", "é".repeat(10_000))}});
        assert_eq!(item_context_text("Title", &fields, 100).trim(), "Title");
        let fields =
            serde_json::json!({"body": [{"value": "<b>café</b>", "summary": "&amp; notes"}]});
        assert_eq!(
            item_context_text("Title", &fields, 100),
            "Title café & notes"
        );
    }

    fn resolved(protocol: ProviderProtocol) -> crate::services::ai_provider::ResolvedProvider {
        crate::services::ai_provider::ResolvedProvider {
            config: crate::services::ai_provider::AiProviderConfig {
                id: "p".to_string(),
                label: "P".to_string(),
                protocol,
                base_url: "https://provider.example/v1".to_string(),
                api_key_env: String::new(),
                models: Vec::new(),
                rate_limit_rpm: 0,
                enabled: true,
            },
            api_key: Some("sk-test".to_string()),
            model: "claude-test".to_string(),
        }
    }

    /// Nothing configures a temperature for query expansion or summaries, so
    /// none is sent: a hard coded 0.3 made every current Claude model answer 400.
    #[test]
    fn search_ai_requests_send_no_temperature() {
        for protocol in [
            ProviderProtocol::Anthropic,
            ProviderProtocol::OpenAiCompatible,
        ] {
            let request = ChatRequest::system_and_user("sys", "user", SEARCH_MAX_TOKENS);
            let (_, body, _) =
                crate::services::ai_tools::build_chat_request(&resolved(protocol), &request, false);
            assert!(body.get("temperature").is_none(), "{protocol:?}: {body}");
        }
    }

    #[test]
    fn normalization_folds_case_and_whitespace() {
        assert_eq!(normalize_query("  Rust   Async "), "rust async");
        assert_eq!(normalize_query("rust async"), "rust async");
        assert_eq!(normalize_query("RUST\tASYNC\n"), "rust async");
    }

    /// The point of normalizing: the same question asked two ways is one cache
    /// entry, so the second asker does not pay for another provider call.
    #[test]
    fn queries_that_differ_only_in_spacing_and_case_share_a_key() {
        let a = expansion_cache_key("  Rust   Async ", "Site", "Slogan");
        let b = expansion_cache_key("rust async", "Site", "Slogan");

        assert_eq!(a, b);
    }

    #[test]
    fn different_queries_get_different_keys() {
        let a = expansion_cache_key("rust async", "Site", "Slogan");
        let b = expansion_cache_key("rust threads", "Site", "Slogan");

        assert_ne!(a, b);
    }

    /// The prompt is built from the site name and slogan, so they belong in the
    /// key: a renamed site must not be served expansions produced under its old
    /// name.
    #[test]
    fn the_prompt_inputs_are_part_of_the_key() {
        let base = expansion_cache_key("rust async", "Site", "Slogan");

        assert_ne!(base, expansion_cache_key("rust async", "Other", "Slogan"));
        assert_ne!(base, expansion_cache_key("rust async", "Site", "Other"));
    }

    /// Length-prefixing the parts stops one triple from colliding with another
    /// that merely concatenates the same way.
    #[test]
    fn adjacent_parts_cannot_run_together_into_the_same_key() {
        assert_ne!(
            expansion_cache_key("ab", "c", "d"),
            expansion_cache_key("a", "bc", "d")
        );
        assert_ne!(
            expansion_cache_key("a", "b", "cd"),
            expansion_cache_key("a", "bc", "d")
        );
    }

    /// A key goes into Redis, so it must be a key: fixed length, tagged prefix,
    /// no user text.
    #[test]
    fn a_key_is_a_hash_and_not_the_query() {
        let key = expansion_cache_key("a query with spaces and 'quotes'", "Site", "");

        assert!(key.starts_with("search_expand:"));
        assert!(!key.contains(' '));
        assert!(!key.contains("query"));
        assert_eq!(key.len(), "search_expand:".len() + 64);
    }
}
