//! Public API route for AI chat with SSE streaming.
//!
//! `POST /api/v1/chat` accepts a JSON body with a user message and returns
//! a Server-Sent Events stream of AI-generated tokens. Requires `use ai`
//! and `use ai chat` permissions.

use std::convert::Infallible;
use std::time::Duration;

use crate::routes::routing::post;
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tower_sessions::Session;

use crate::error::AppError;
use crate::routes::helpers::require_csrf_header;
use crate::services::ai_chat::{ChatRole, ChatStreamEvent, ChatTurn};
use crate::services::ai_provider::{AiCallError, AiCaller};
use crate::state::AppState;

// =============================================================================
// Rate limiter
// =============================================================================

/// Count one chat request for a user against the hourly limit.
///
/// Returns `true` if the request is allowed. Counted in Redis by the shared
/// [`RateLimiter`](crate::middleware::RateLimiter), so a limit of N is N across
/// every server, not N per server. A limit of 0 means unlimited.
async fn check_chat_rate_limit(state: &AppState, user_key: &str, limit_per_hour: u32) -> bool {
    if limit_per_hour == 0 {
        return true;
    }
    state
        .rate_limiter()
        .check_limit(
            CHAT_RATE_CATEGORY,
            user_key,
            limit_per_hour,
            Duration::from_secs(3600),
        )
        .await
        .is_ok()
}

/// The rate limiter category the chat limit counts under.
const CHAT_RATE_CATEGORY: &str = "chat";

/// Clear every user's chat count.
///
/// This is `pub` (but `#[doc(hidden)]`) solely for integration tests in the
/// separate `tests/` crate. Not part of the public API — do not call from
/// production code.
#[doc(hidden)]
pub async fn clear_chat_rate_limits(state: &AppState) {
    state
        .rate_limiter()
        .reset_category(CHAT_RATE_CATEGORY)
        .await;
}

// =============================================================================
// Request types
// =============================================================================

/// Chat request body.
#[derive(Debug, Deserialize)]
pub struct ChatInput {
    /// User's chat message.
    pub message: String,
    /// The language of the page the visitor is chatting from (its `<html
    /// lang>`), which the site negotiated for that page. `/api` requests are
    /// not negotiated themselves, so this is how a reply can follow the page.
    /// Ignored unless it is one of the site's languages.
    #[serde(default)]
    pub language: Option<String>,
}

/// The visitor's language for a chat request: the page's language when the
/// client sent one the site knows, else the session's chosen language, else
/// the first known language in `Accept-Language`, else the site default.
///
/// This deliberately differs from page negotiation (`select_language`), which
/// puts the session before the URL prefix: the page language already came out
/// of that negotiation, session included, so it is the language the visitor
/// is reading, and the reply should match it even when the session has since
/// changed. The fallbacks are the page order without its URL step.
pub(crate) fn chat_language(
    asked: Option<&str>,
    session: Option<&str>,
    headers: &HeaderMap,
    languages: &crate::middleware::language::LanguageSet,
) -> String {
    let known = languages.known();
    let is_known = |lang: &str| known.iter().any(|k| k == lang);
    if let Some(lang) = asked.map(str::trim).filter(|l| is_known(l)) {
        return lang.to_string();
    }
    if let Some(lang) = session.filter(|l| is_known(l)) {
        return lang.to_string();
    }
    if let Some(accept) = headers.get(axum::http::header::ACCEPT_LANGUAGE) {
        let mut request = axum::http::Request::new(axum::body::Body::empty());
        request
            .headers_mut()
            .insert(axum::http::header::ACCEPT_LANGUAGE, accept.clone());
        if let Some(lang) = languages
            .negotiators()
            .iter()
            .find_map(|n| n.negotiate(&request))
            .filter(|l| is_known(l))
        {
            return lang;
        }
    }
    languages.default_language().to_string()
}

/// What the usage log records the chatbot's calls as.
const CHAT_USAGE_SOURCE: &str = crate::services::ai_provider::KernelAiSource::VisitorChat
    .entry()
    .0;

/// Session key for conversation history.
const CHAT_HISTORY_KEY: &str = "chat_history";

/// The session key the chat history is kept under: [`CHAT_HISTORY_KEY`],
/// with the site appended in a `host` mode scope (hosted tenancy part 6), so
/// a session that reaches two sites never carries one site's turns into the
/// other's model request. Unchanged outside a scope.
fn chat_history_key() -> String {
    match crate::tenant_scope::tenant() {
        Some(tenant) => format!("{CHAT_HISTORY_KEY}:{tenant}"),
        None => CHAT_HISTORY_KEY.to_string(),
    }
}

/// Maximum length for assistant messages stored in session history.
const MAX_ASSISTANT_MESSAGE_LEN: usize = 32_768;

/// The turns of a stored history that make a whole exchange: each question
/// directly followed by its answer, in order.
///
/// A question with no answer after it is left out: its stream failed, was cut
/// off or is still running in another tab, or it was stored by a release that
/// lost answers. Sent to the model, it reads as a question still to answer,
/// and the next reply answers it again alongside the new one.
fn answered_turns(history: Vec<ChatTurn>) -> Vec<ChatTurn> {
    let mut turns = Vec::with_capacity(history.len());
    let mut entries = history.into_iter().peekable();
    while let Some(turn) = entries.next() {
        if turn.role == ChatRole::User
            && entries
                .peek()
                .is_some_and(|next| next.role == ChatRole::Assistant)
        {
            turns.push(turn);
            if let Some(answer) = entries.next() {
                turns.push(answer);
            }
        }
    }
    turns
}

/// The last `max_history_turns` exchanges of `history`.
fn last_turns(history: Vec<ChatTurn>, max_history_turns: u32) -> Vec<ChatTurn> {
    let max_entries = (max_history_turns as usize) * 2;
    let skip = history.len().saturating_sub(max_entries);
    history.into_iter().skip(skip).collect()
}

/// Store one exchange, the question and the reply its stream finished with,
/// at the end of the conversation, trimmed to `max_history_turns`.
///
/// The two are stored together, once the reply is complete, so the history
/// never holds a question without its answer and two exchanges that overlap
/// (two tabs on one session) each stay a pair.
///
/// This runs inside the streamed response body, after the session layer has
/// already written the session: it does that once, when the handler returns
/// the response, before the body streams. A turn only inserted here would stay
/// in memory and never reach the store, so the session is saved here
/// explicitly. It is reloaded from the store first, so this request's copy
/// from before the stream does not replace what other requests have written
/// since (the next CSRF token, a language).
///
/// Nothing is stored when the session no longer exists: it ended meanwhile (a
/// sign out), and a reply must not bring it back.
async fn save_exchange(
    session: &Session,
    history_key: &str,
    question: ChatTurn,
    reply: String,
    max_history_turns: u32,
) {
    if let Err(e) = session.load().await {
        tracing::warn!(error = %e, "failed to reload the session to save the chat reply");
        return;
    }
    let mut history: Vec<ChatTurn> = session
        .get(history_key)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    // Reading a session the store no longer holds leaves it without an id.
    if session.id().is_none() {
        return;
    }
    history.push(question);
    history.push(ChatTurn {
        role: ChatRole::Assistant,
        content: reply,
        timestamp: chrono::Utc::now().timestamp(),
    });
    let history = last_turns(answered_turns(history), max_history_turns);
    if let Err(e) = session.insert(history_key, &history).await {
        tracing::warn!(error = %e, "failed to add the chat reply to the session history");
        return;
    }
    if let Err(e) = session.save().await {
        tracing::warn!(error = %e, "failed to save the session with the chat reply");
    }
}

// =============================================================================
// Handler
// =============================================================================

/// POST /api/v1/chat — streaming chat endpoint.
///
/// Returns an SSE stream of token events. Requires authentication with
/// `use ai` and `use ai chat` permissions.
async fn chat_handler(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(input): Json<ChatInput>,
) -> Response {
    // CSRF check
    if require_csrf_header(&session, &headers).await.is_err() {
        return AppError::forbidden("Invalid or missing CSRF token").into_response();
    }

    // Auth check: the signed-in, active user, or the JSON 401.
    let user = match crate::routes::helpers::require_login_json(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    let uid = user.id;

    // Permission check: use ai + use ai chat. `user_has_permission` is the
    // effective answer and already returns true for a site administrator, so
    // the hand-written `if !user.is_admin` wrapper that used to sit here was a
    // second copy of the same bypass (BL-33). One bypass, in one place.
    let has_base = state
        .permissions()
        .user_has_permission(&user, "use ai")
        .await
        .unwrap_or(false);
    let has_chat = state
        .permissions()
        .user_has_permission(&user, "use ai chat")
        .await
        .unwrap_or(false);

    if !has_base || !has_chat {
        return AppError::forbidden("Permission required: use ai chat").into_response();
    }

    // Validate input
    let message = input.message.trim().to_string();
    if message.is_empty() {
        return AppError::bad_request("Message cannot be empty").into_response();
    }
    if message.len() > 4096 {
        return AppError::bad_request("Message too long (max 4096 characters)").into_response();
    }

    if let Err(e) = state
        .ai_providers()
        .ai_allowed(crate::services::ai_switch::AiFeature::VisitorChat)
        .await
    {
        return e.into_response();
    }

    // Load config
    let config = match state.ai_chat().load_config().await {
        Ok(c) => c,
        Err(e) => {
            return AppError::internal_ctx(e, "load chat configuration").into_response();
        }
    };

    // Rate limit check — placed after auth/validation so failed auth doesn't
    // consume rate tokens, but before provider resolution and budget check to
    // protect server resources from request floods. Rate tokens are consumed
    // even if the budget check later denies the request; this is intentional
    // since rate limiting protects server resources, not billing.
    let rate_key = uid.to_string();
    if !check_chat_rate_limit(&state, &rate_key, config.rate_limit_per_hour).await {
        return (AppError::RateLimited {
            retry_after_secs: 3600,
            category: "chat".to_string(),
        })
        .into_response();
    }

    // Resolve provider BEFORE streaming so we can check budget
    let resolved = match state.ai_chat().resolve_chat_provider().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "no chat provider resolved");
            return AppError::service_unavailable("AI", "No AI provider is configured for chat")
                .into_response();
        }
    };
    let provider_id = resolved.config.id.clone();

    // Load conversation history from session: its whole exchanges, the
    // last `max_history_turns` of them.
    let history_key = chat_history_key();
    let history: Vec<ChatTurn> = session
        .get(&history_key)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let history = last_turns(answered_turns(history), config.max_history_turns);

    // Build the core prompt with its substitutions
    let site_name = crate::models::SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());

    // The site's guidance, below the core prompt. A profile that cannot be
    // read is logged and the chat goes on under the core rules alone.
    let profile = match state.ai_profile().load_shared().await {
        Ok(profile) => profile,
        Err(e) => {
            tracing::warn!(error = %e, "could not load the AI profile; no site guidance");
            std::sync::Arc::default()
        }
    };
    let site_default = state.default_language();
    let visitor_language =
        if profile.language == crate::services::ai_profile::LanguagePolicy::FollowVisitor {
            let session_language: Option<String> = session
                .get::<Option<String>>(crate::middleware::language::SESSION_ACTIVE_LANGUAGE)
                .await
                .ok()
                .flatten()
                .flatten();
            chat_language(
                input.language.as_deref(),
                session_language.as_deref(),
                &headers,
                &state.languages(),
            )
        } else {
            site_default.clone()
        };
    let guidance = profile.render(
        crate::services::ai_profile::Surface::Chatbot,
        None,
        &crate::services::ai_profile::ReplyLanguage {
            request: &visitor_language,
            site_default: &site_default,
        },
    );
    let assistant_name = profile
        .resolve(crate::services::ai_profile::Surface::Chatbot, None)
        .persona_name
        .unwrap_or_default();
    let core_prompt = config.core_prompt_for(&site_name, &assistant_name);

    // RAG context
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let rag_context = state
        .ai_chat()
        .search_for_context(&message, &config, &viewer, state.items())
        .await;

    // Build messages
    let messages = state.ai_chat().build_messages(
        &core_prompt,
        guidance.as_deref(),
        &rag_context,
        &history,
        &message,
    );

    // The question is stored with its answer when the stream completes
    // (`save_exchange`), never alone.
    let question = ChatTurn {
        role: ChatRole::User,
        content: message.clone(),
        timestamp: chrono::Utc::now().timestamp(),
    };

    // Execute streaming request using the same resolved provider used for budget check (no TOCTOU).
    // A failed start shows a sentence: the provider's own text is in the log
    // (`log_provider_failure`), never in the browser (B55).
    let caller = AiCaller::user(uid, CHAT_USAGE_SOURCE).for_profile_surface(
        profile.surface_key(crate::services::ai_profile::Surface::Chatbot, None),
    );
    let stream = match state
        .ai_chat()
        .execute_streaming(messages, &config, &resolved, &caller)
        .await
    {
        Ok(s) => s,
        // The send path holds the call to the person's budget before it leaves.
        Err(AiCallError::Disabled(disabled)) => {
            return disabled.into_response();
        }
        Err(AiCallError::BudgetExceeded) => {
            return (AppError::RateLimited {
                retry_after_secs: 3600,
                category: "token_budget".to_string(),
            })
            .into_response();
        }
        Err(e) => {
            tracing::warn!(error = %e, provider = %provider_id, "AI chat stream failed to start");
            return AppError::service_unavailable("AI", e.user_message()).into_response();
        }
    };

    // Wrap the provider stream in our normalized SSE events.
    //
    // Client-disconnect detection: Axum drops the SSE response body when the
    // client disconnects, which cascades through async_stream → provider byte
    // stream → reqwest response. The TCP connection to the provider is closed,
    // stopping further token generation. No explicit abort logic is needed.
    let session_for_stream = session.clone();
    let history_key_for_stream = history_key.clone();
    let max_history_turns = config.max_history_turns;

    let sse_stream = async_stream::stream! {
        use tokio_stream::StreamExt;
        let mut pinned = stream;
        let mut accumulated_text = String::new();

        while let Some(event) = pinned.as_mut().next().await {
            match event {
                ChatStreamEvent::Token(text) => {
                    // Accumulate for server-side history save, avoiding the
                    // race condition in client-side save_history (F7).
                    if accumulated_text.len() < MAX_ASSISTANT_MESSAGE_LEN {
                        accumulated_text.push_str(&text);
                    }
                    let data = serde_json::json!({"type": "token", "text": text});
                    // Infallible: serde_json::Value to string cannot fail.
                    let json_str = serde_json::to_string(&data).unwrap_or_default();
                    yield Ok::<_, Infallible>(Event::default().data(json_str));
                }
                ChatStreamEvent::Done { prompt_tokens, completion_tokens, total_tokens } => {
                    // Save assistant message to session history server-side.
                    let mut msg = std::mem::take(&mut accumulated_text);
                    if !msg.is_empty() {
                        if msg.len() > MAX_ASSISTANT_MESSAGE_LEN {
                            let mut end = MAX_ASSISTANT_MESSAGE_LEN;
                            while end > 0 && !msg.is_char_boundary(end) {
                                end -= 1;
                            }
                            msg.truncate(end);
                        }
                        save_exchange(
                            &session_for_stream,
                            &history_key_for_stream,
                            question.clone(),
                            msg,
                            max_history_turns,
                        )
                        .await;
                    }

                    // The send path recorded the call's usage and cost when
                    // the provider's stream reported it.

                    // F6: Do NOT include assistant_message in the done event — the
                    // client JS already accumulates tokens in its own variable.
                    let data = serde_json::json!({
                        "type": "done",
                        "usage": {
                            "prompt_tokens": prompt_tokens,
                            "completion_tokens": completion_tokens,
                            "total_tokens": total_tokens,
                        },
                    });
                    // Infallible: serde_json::Value to string cannot fail.
                    let json_str = serde_json::to_string(&data).unwrap_or_default();
                    yield Ok::<_, Infallible>(Event::default().data(json_str));
                }
                ChatStreamEvent::Error(msg) => {
                    // Log the full provider error server-side but send a generic
                    // message to the client to avoid leaking provider details.
                    let public_message = if msg == crate::services::ai_switch::DISABLED_MESSAGE {
                        crate::services::ai_switch::DISABLED_MESSAGE
                    } else {
                        tracing::warn!(error = %msg, "AI chat stream error");
                        "An error occurred while generating the response."
                    };
                    let data = serde_json::json!({
                        "type": "error",
                        "message": public_message
                    });
                    // Infallible: serde_json::Value to string cannot fail.
                    let json_str = serde_json::to_string(&data).unwrap_or_default();
                    yield Ok::<_, Infallible>(Event::default().data(json_str));
                }
            }
        }
    };

    Sse::new(sse_stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response()
}

// =============================================================================
// Router
// =============================================================================

/// Build the chat API router.
pub fn api() -> super::api::ApiRoutes {
    use axum::extract::DefaultBodyLimit;

    // The chat endpoint receives a JSON message (max 4096 chars) plus JSON
    // overhead. Cap at 8 KiB to prevent abuse while allowing legitimate payloads.
    let chat_route = post(chat_handler).layer(DefaultBodyLimit::max(8 * 1024));

    super::api::ApiRoutes::new("ai").route(
        axum::http::Method::POST,
        "/chat",
        chat_route,
        super::api::doc("AI chatbot with SSE streaming response").stream(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(role: ChatRole, content: &str) -> ChatTurn {
        ChatTurn {
            role,
            content: content.to_string(),
            timestamp: 0,
        }
    }

    fn contents(history: &[ChatTurn]) -> Vec<&str> {
        history.iter().map(|t| t.content.as_str()).collect()
    }

    /// A question without its answer (a stream that failed or was cut off,
    /// or a history from a release that lost answers) never reaches the model
    /// again; whole exchanges are kept in order.
    #[test]
    fn only_answered_questions_are_kept() {
        use ChatRole::{Assistant, User};
        let history = vec![
            turn(User, "q1"),
            turn(User, "q2"),
            turn(Assistant, "a2"),
            turn(Assistant, "stray"),
            turn(User, "q3"),
            turn(Assistant, "a3"),
            turn(User, "q4"),
        ];
        assert_eq!(contents(&answered_turns(history)), ["q2", "a2", "q3", "a3"]);
        let questions_only = vec![turn(User, "q1"), turn(User, "q2"), turn(User, "q3")];
        assert!(answered_turns(questions_only).is_empty());
    }

    /// The history keeps the last `max_history_turns` exchanges.
    #[test]
    fn the_history_keeps_the_last_turns() {
        use ChatRole::{Assistant, User};
        let history = vec![
            turn(User, "q1"),
            turn(Assistant, "a1"),
            turn(User, "q2"),
            turn(Assistant, "a2"),
        ];
        assert_eq!(contents(&last_turns(history.clone(), 1)), ["q2", "a2"]);
        assert_eq!(contents(&last_turns(history, 5)), ["q1", "a1", "q2", "a2"]);
    }

    /// A site's chat history is kept apart from another site's in one
    /// session; outside a scope the key is the one it always was.
    #[tokio::test]
    async fn the_chat_history_key_names_the_site() {
        assert_eq!(chat_history_key(), CHAT_HISTORY_KEY);
        let on = |tenant| {
            crate::tenant_scope::scope(
                crate::tenant_scope::Scope {
                    tenant,
                    network_host: false,
                },
                async { chat_history_key() },
            )
        };
        let key_a = on(uuid::Uuid::now_v7()).await;
        let key_b = on(uuid::Uuid::now_v7()).await;
        assert_ne!(key_a, key_b);
        assert_ne!(key_a, CHAT_HISTORY_KEY);
    }
}
