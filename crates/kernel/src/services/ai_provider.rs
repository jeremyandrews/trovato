//! AI provider registry for managing LLM and AI service configurations.
//!
//! Stores provider configurations in `site_config` (JSONB). A provider's API
//! key is either stored, sealed under `ENCRYPTION_KEY` in a table of its own
//! ([`crate::models::ai_provider_key`]), or named as an environment variable,
//! never both. `AiProviderService::resolve_api_key` is the one place either
//! becomes a key, at send time; the plain key is never in `site_config`, a
//! template, a log line or a plugin's hands.
//!
//! ## Security
//!
//! - A stored key is bound to its site, its provider and the scheme, host and
//!   port of the provider's address: pointing the provider elsewhere, by any
//!   path, leaves a key that cannot be opened, and then nothing is sent.
//! - API key env var names are validated against an allowlist pattern and a
//!   denylist of known-sensitive process variables.
//! - Base URLs are validated for scheme (http/https only) and blocked from
//!   targeting private/link-local network ranges (SSRF prevention).
//! - CRUD operations on `site_config` are serialized via a `tokio::sync::Mutex`
//!   to prevent lost updates from concurrent read-modify-write cycles.

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Mutex;

use crate::circuit_breaker::{BreakerConfig, CircuitBreaker};
use crate::models::{AiProviderKey, SiteConfig};
use crate::net_policy::is_disallowed_ip;
use crate::secret_box::SecretBox;
use crate::services::ai_chat::ChatStreamEvent;
use crate::services::ai_token_budget::{AiTokenBudgetService, BudgetAction, UsageLogEntry};
use crate::services::ai_tools::{self, ChatCompletion, ChatMessage, ToolSpec};

// =============================================================================
// Data types
// =============================================================================

/// The kind of AI operation a provider can serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiOperationType {
    /// Conversational / completion.
    Chat,
    /// Text embedding.
    Embedding,
    /// Image generation.
    ImageGeneration,
    /// Speech-to-text transcription.
    SpeechToText,
    /// Text-to-speech synthesis.
    TextToSpeech,
    /// Content moderation.
    Moderation,
}

impl AiOperationType {
    /// All known operation types.
    pub const ALL: &'static [Self] = &[
        Self::Chat,
        Self::Embedding,
        Self::ImageGeneration,
        Self::SpeechToText,
        Self::TextToSpeech,
        Self::Moderation,
    ];

    /// Stable snake_case key for this operation, matching the serde
    /// representation. Used to key per-operation timeout / breaker-window config
    /// (P11c / D-43) without a serde round-trip.
    pub fn config_key(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Embedding => "embedding",
            Self::ImageGeneration => "image_generation",
            Self::SpeechToText => "speech_to_text",
            Self::TextToSpeech => "text_to_speech",
            Self::Moderation => "moderation",
        }
    }
}

impl fmt::Display for AiOperationType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chat => write!(f, "Chat"),
            Self::Embedding => write!(f, "Embedding"),
            Self::ImageGeneration => write!(f, "Image Generation"),
            Self::SpeechToText => write!(f, "Speech to Text"),
            Self::TextToSpeech => write!(f, "Text to Speech"),
            Self::Moderation => write!(f, "Moderation"),
        }
    }
}

/// Wire protocol spoken by the provider endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProtocol {
    /// OpenAI-compatible REST API (covers OpenAI, Azure, Ollama, vLLM).
    OpenAiCompatible,
    /// Anthropic Messages API.
    Anthropic,
}

impl fmt::Display for ProviderProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenAiCompatible => write!(f, "OpenAI Compatible"),
            Self::Anthropic => write!(f, "Anthropic"),
        }
    }
}

/// What a screen may say about a provider's key
/// ([`AiProviderService::key_refs`]), for a template to turn into words:
/// never the key, nor its sealed form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRefDisplay {
    /// A stored key this server can use, ending in these characters (none
    /// for a key too short to show any).
    Stored(String),
    /// A stored key that cannot be opened and so is not sent: the provider's
    /// address changed, or `ENCRYPTION_KEY` did. It has to be entered again.
    StoredUnusable,
    /// The provider names no environment variable at all.
    NotConfigured,
    /// The named variable currently holds a value.
    Set(String),
    /// The named variable is not currently set in the environment.
    NotSet(String),
}

/// Longest API key that may be stored, in bytes.
const PROVIDER_KEY_MAX: usize = 4_096;

/// Shortest key whose last four characters are shown: of a shorter one they
/// would be too much of the key.
const LAST_FOUR_MIN_LEN: usize = 12;

/// The `SecretBox` purpose AI provider keys are sealed under.
const PROVIDER_KEY_PURPOSE: &str = "ai.provider_key";

/// An API key a person entered, checked. Its `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderKey(String);

impl ProviderKey {
    /// Check a typed key, without the spaces a paste brings along. The key
    /// travels in an HTTP header, so it must be visible ASCII; the message
    /// never repeats it.
    pub fn parse(typed: &str) -> Result<Self, &'static str> {
        let key = typed.trim();
        if key.is_empty() {
            return Err("Enter the API key.");
        }
        if key.len() > PROVIDER_KEY_MAX || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(
                "This is not an API key: it is too long, or has spaces or characters no key has.",
            );
        }
        Ok(Self(key.to_string()))
    }

    /// The last four characters, or nothing for a short key.
    fn last_four(&self) -> &str {
        if self.0.len() < LAST_FOUR_MIN_LEN {
            return "";
        }
        // ASCII, so every byte offset is a character boundary.
        &self.0[self.0.len() - 4..]
    }
}

impl fmt::Debug for ProviderKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProviderKey(<redacted>)")
    }
}

/// What saving a provider does to its stored key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChange {
    /// Leave it as it is.
    Keep,
    /// Store this one in its place.
    Set(ProviderKey),
    /// Remove it.
    Remove,
}

/// A stored key that cannot be used, so the provider is not called at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("The stored API key can no longer be read. Enter the key again.")]
pub struct KeyUnusable;

/// The scheme, host and port of a provider's address: what a stored key is
/// bound to. `None` for an address with no host, which no send accepts.
fn provider_origin(base_url: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(format!("{}://{host}:{port}", url.scheme()))
}

/// Whether two provider addresses name one server, so a key stored for the
/// one opens for the other.
pub fn same_origin(a: &str, b: &str) -> bool {
    provider_origin(a).is_some_and(|origin| Some(origin) == provider_origin(b))
}

/// The associated data a stored key is sealed with: site, provider id and
/// origin. The id's length comes before it, so no two of these read alike.
fn provider_key_aad(site: uuid::Uuid, provider_id: &str, origin: &str) -> Vec<u8> {
    let mut aad = site.as_bytes().to_vec();
    aad.extend_from_slice(&(provider_id.len() as u64).to_be_bytes());
    aad.extend_from_slice(provider_id.as_bytes());
    aad.extend_from_slice(origin.as_bytes());
    aad
}

/// A model bound to a specific operation type within a provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationModel {
    /// Which operation this model serves.
    pub operation: AiOperationType,
    /// Model identifier (e.g. "gpt-4o", "claude-sonnet-4-20250514").
    pub model: String,
}

/// Persisted provider configuration (stored as JSONB in `site_config`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiProviderConfig {
    /// Unique identifier (UUID).
    pub id: String,
    /// Human-readable label (e.g. "OpenAI Production").
    pub label: String,
    /// Wire protocol.
    pub protocol: ProviderProtocol,
    /// Base URL for the API (e.g. `https://api.openai.com/v1`).
    pub base_url: String,
    /// Name of the environment variable that holds the API key; empty for a
    /// provider with a stored key, or with none.
    pub api_key_env: String,
    /// Models available on this provider, keyed by operation type.
    pub models: Vec<OperationModel>,
    /// Rate limit in requests per minute (0 = unlimited).
    pub rate_limit_rpm: u32,
    /// Whether this provider is active.
    pub enabled: bool,
}

/// Default provider assignments: operation type → provider ID.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AiDefaults {
    /// Map from operation type to the provider ID that serves it.
    #[serde(flatten)]
    pub defaults: HashMap<AiOperationType, String>,
}

/// A provider config with its API key resolved at runtime.
///
/// This type is intentionally **not** `Serialize` — the resolved key must
/// never be persisted or sent across the WASM boundary.
pub struct ResolvedProvider {
    /// The full provider configuration.
    pub config: AiProviderConfig,
    /// The resolved API key (stored, or from the environment variable), if
    /// the provider has one.
    pub api_key: Option<String>,
    /// The model identifier for the requested operation.
    pub model: String,
}

/// The result of an embedding request: the vector plus the model that
/// produced it.
///
/// The model is carried alongside the vector so that callers that store and
/// later search embeddings use the identical model string — `item_embeddings`
/// similarity search filters by model, so a mismatch silently yields no
/// results. Returning the model from the single resolution point (`embed`)
/// makes write-time and read-time agree by construction.
#[derive(Debug, Clone)]
pub struct EmbeddingResult {
    /// The embedding vector.
    pub vector: Vec<f32>,
    /// The model identifier that was requested and that keys the stored
    /// vector.
    pub model: String,
    /// The model the provider reports having served (an alias may resolve to
    /// a dated name); the requested model when the response names none.
    pub served_model: String,
    /// Input tokens the provider reported.
    pub prompt_tokens: u32,
    /// Total tokens the provider reported (the input tokens when it reported
    /// no total).
    pub total_tokens: u32,
    /// Round-trip latency in milliseconds.
    pub latency_ms: u64,
    /// The estimated cost the send path recorded for the call; `None` for an
    /// unpriced model.
    pub cost_estimate: Option<f64>,
}

/// Who an AI call is made for.
///
/// Selects the timeout plane (request or background) and, from the principal,
/// the budget the call is held to and the `ai_usage_log` row it writes.
#[derive(Debug, Clone)]
pub struct AiCaller {
    plugin_source: bool,
    /// What the usage log records as the caller (`ai_usage_log.plugin_name`):
    /// a plugin's name, or a `kernel_*` name for the kernel's own features.
    pub source: String,
    /// Whose call it is.
    pub principal: AiPrincipal,
    /// Whether the call runs off the request path, which selects the
    /// background timeout.
    pub background: bool,
    /// The AI profile surface this call speaks for (`chatbot`, `assistant`,
    /// `assistant:<scope>`), set by the kernel features that send a profile
    /// guided system message. Such a call's usage row also records the hash
    /// of the system message it sent.
    pub profile_surface: Option<String>,
}

/// Origin names used by kernel AI calls and their feature switches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KernelAiSource {
    VisitorChat,
    Assistant,
    WritingAssist,
    Search,
    Sentiment,
    SemanticFilter,
    Translate,
}

impl KernelAiSource {
    /// The stable usage label and the switch controlling that source.
    pub(crate) const fn entry(self) -> (&'static str, super::ai_switch::AiFeature) {
        use super::ai_switch::AiFeature;
        match self {
            Self::VisitorChat => (crate::plugin::names::KERNEL_CHAT, AiFeature::VisitorChat),
            Self::Assistant => (crate::plugin::names::KERNEL_ASSISTANT, AiFeature::Assistant),
            Self::WritingAssist => (crate::plugin::names::AI, AiFeature::Generation),
            Self::Search => (crate::plugin::names::KERNEL_SEARCH, AiFeature::Search),
            Self::Sentiment => (
                crate::plugin::names::KERNEL_SEARCH_SENTIMENT,
                AiFeature::Search,
            ),
            Self::SemanticFilter => (
                crate::plugin::names::KERNEL_SEMANTIC_SEARCH,
                AiFeature::Search,
            ),
            Self::Translate => (crate::plugin::names::TRANSLATE, AiFeature::Generation),
        }
    }

    /// Every source.
    pub(crate) const ALL: [Self; 7] = [
        Self::VisitorChat,
        Self::Assistant,
        Self::WritingAssist,
        Self::Search,
        Self::Sentiment,
        Self::SemanticFilter,
        Self::Translate,
    ];
}

/// Whose call an AI call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiPrincipal {
    /// A signed-in person: held to their per-user or per-role budget.
    User(uuid::Uuid),
    /// An anonymous visitor, or work done on one's behalf.
    Anonymous,
    /// A plugin's background call (cron, queue worker): held to the plugin's
    /// background token and currency budgets.
    Plugin,
    /// The kernel's own housekeeping, such as its search features.
    Kernel,
}

impl AiCaller {
    /// Assign one feature to every supported caller and operation.
    pub fn feature(&self, op: AiOperationType) -> super::ai_switch::AiFeature {
        use super::ai_switch::AiFeature::*;
        match op {
            AiOperationType::Embedding => Search,
            AiOperationType::Chat if !self.plugin_source => KernelAiSource::ALL
                .into_iter()
                .map(KernelAiSource::entry)
                .find(|(name, _)| *name == self.source)
                .map_or(Generation, |(_, feature)| feature),
            AiOperationType::Chat
            | AiOperationType::ImageGeneration
            | AiOperationType::Moderation
            | AiOperationType::SpeechToText
            | AiOperationType::TextToSpeech => Generation,
        }
    }

    /// A plugin serving whoever `user` is, whose name cannot select a kernel
    /// feature: [`Self::for_context`], or [`Self::plugin_background`] for the
    /// `system` account.
    pub fn plugin_for(user: &crate::tap::UserContext, plugin: impl Into<String>) -> Self {
        if user.is_background() {
            return Self::plugin_background(plugin);
        }
        let mut caller = Self::for_context(user, plugin);
        caller.plugin_source = true;
        caller
    }

    /// A call made for whoever `user` is, decided by who is acting and never
    /// by an id: a person is held to their own budget, the anonymous visitor
    /// to the shared anonymous cap, and the `system` account's work is the
    /// kernel's own, off the request path.
    pub fn for_context(user: &crate::tap::UserContext, source: impl Into<String>) -> Self {
        match user.actor() {
            crate::tap::Actor::User(id) => Self::user(id, source),
            crate::tap::Actor::Anonymous => Self::anonymous(source),
            crate::tap::Actor::System(_) => Self::kernel(source, true),
        }
    }

    /// A call made for the signed in person `user_id`.
    pub fn user(user_id: uuid::Uuid, source: impl Into<String>) -> Self {
        Self {
            plugin_source: false,
            source: source.into(),
            principal: AiPrincipal::User(user_id),
            background: false,
            profile_surface: None,
        }
    }

    /// A call made for an anonymous visitor.
    pub fn anonymous(source: impl Into<String>) -> Self {
        Self {
            plugin_source: false,
            source: source.into(),
            principal: AiPrincipal::Anonymous,
            background: false,
            profile_surface: None,
        }
    }

    /// A plugin's background call.
    pub fn plugin_background(plugin: impl Into<String>) -> Self {
        Self {
            plugin_source: true,
            source: plugin.into(),
            principal: AiPrincipal::Plugin,
            background: true,
            profile_surface: None,
        }
    }

    /// The kernel's own work, on or off the request path.
    pub fn kernel(source: impl Into<String>, background: bool) -> Self {
        Self {
            plugin_source: false,
            source: source.into(),
            principal: AiPrincipal::Kernel,
            background,
            profile_surface: None,
        }
    }

    /// The same caller, speaking for the AI profile surface `surface`.
    pub fn for_profile_surface(mut self, surface: impl Into<String>) -> Self {
        self.profile_surface = Some(surface.into());
        self
    }

    /// The same caller, off the request path.
    pub fn in_background(mut self) -> Self {
        self.background = true;
        self
    }

    /// The user id the usage log records: the person's,
    /// [`crate::services::ai_token_budget::ANONYMOUS_USAGE_KEY`] for an
    /// anonymous visitor (so the site-level anonymous cap can meter it), and
    /// none for a plugin's background call or the kernel's own work.
    pub fn user_id(&self) -> Option<uuid::Uuid> {
        match self.principal {
            AiPrincipal::User(id) => Some(id),
            AiPrincipal::Anonymous => Some(crate::services::ai_token_budget::ANONYMOUS_USAGE_KEY),
            AiPrincipal::Plugin | AiPrincipal::Kernel => None,
        }
    }
}

/// One chat completion request, in the protocol-neutral shape the send path
/// turns into either provider's wire format.
#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    /// The conversation.
    pub messages: Vec<ChatMessage>,
    /// Tools offered to the model; empty sends no tools at all.
    pub tools: Vec<ToolSpec>,
    /// Most tokens to generate. `None` omits it for an OpenAI-compatible
    /// provider; Anthropic requires one and gets 1024.
    pub max_tokens: Option<u32>,
    /// Sent only when set: Anthropic models newer than `claude-sonnet-4-6`
    /// answer 400 to a request that carries `temperature` at all.
    pub temperature: Option<f32>,
    /// Nucleus sampling, sent only when set.
    pub top_p: Option<f32>,
    /// Stop sequences, sent only when there are any.
    pub stop: Vec<String>,
    /// A timeout the calling feature configures for itself (the AI
    /// Assistant's per-call timeout). `None` takes the `ai_timeouts` value.
    pub timeout: Option<Duration>,
}

impl ChatRequest {
    /// A system prompt and one user message.
    pub fn system_and_user(system: &str, user: &str, max_tokens: u32) -> Self {
        Self {
            messages: vec![
                ChatMessage::System(system.to_string()),
                ChatMessage::User(user.to_string()),
            ],
            max_tokens: Some(max_tokens),
            ..Self::default()
        }
    }
}

/// A started chat stream.
pub type ChatEventStream =
    std::pin::Pin<Box<dyn futures_core::Stream<Item = ChatStreamEvent> + Send>>;

/// Why an AI call failed, at the granularity a caller needs to say something
/// useful. The `Display` text never carries the provider's response body:
/// that goes to the log, and [`Self::user_message`] is what a person sees.
#[derive(Debug, thiserror::Error)]
pub enum AiCallError {
    /// A site or operator restriction.
    #[error(transparent)]
    Disabled(#[from] super::ai_switch::AiDisabled),
    /// The provider's base URL targets an address the kernel refuses.
    #[error("the AI provider's base URL is refused")]
    BaseUrlRefused,
    /// The provider rejected our credentials (401/403).
    #[error("the AI provider rejected the site's credentials")]
    Unauthorized,
    /// The provider rate-limited us (429).
    #[error("the AI provider is rate limiting this site")]
    RateLimited,
    /// Any other non-2xx status.
    #[error("the AI provider returned HTTP {status}")]
    Provider {
        /// The HTTP status the provider returned.
        status: u16,
        /// A truncated copy of the body, for the log only.
        detail: String,
    },
    /// The call did not complete within the timeout.
    #[error("the AI provider did not answer within the timeout")]
    Timeout,
    /// The circuit breaker for this operation is open.
    #[error("the AI provider circuit breaker is open")]
    BreakerOpen,
    /// The transport failed.
    #[error("the request to the AI provider failed: {0}")]
    Transport(String),
    /// The response was not the shape we parse.
    #[error("the AI provider's response could not be read: {0}")]
    Malformed(String),
    /// The provider cannot serve this operation.
    #[error("{0}")]
    Unsupported(String),
    /// The caller's token or currency budget for this period is spent.
    #[error("the AI budget for this period is spent")]
    BudgetExceeded,
}

impl AiCallError {
    /// A short, provider-agnostic sentence for the person. The detail belongs
    /// in the log, never here.
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::Disabled(_) => super::ai_switch::DISABLED_MESSAGE,
            Self::Unauthorized => "The model provider refused the request.",
            Self::RateLimited => "The model provider is busy. Try again shortly.",
            Self::Timeout => "The model took too long to answer.",
            Self::BreakerOpen | Self::BaseUrlRefused | Self::Unsupported(_) => {
                "The model provider is unavailable right now."
            }
            Self::Provider { .. } | Self::Transport(_) | Self::Malformed(_) => {
                "Something went wrong talking to the model provider."
            }
            Self::BudgetExceeded => "The AI usage limit for this period has been reached.",
        }
    }
}

/// Longest slice of a provider's error body kept in an [`AiCallError`].
const ERROR_DETAIL_MAX: usize = 500;

/// Send a provider request inside the telemetry span, naming the provider and
/// model on it.
async fn send_traced(
    builder: reqwest::RequestBuilder,
    resolved: &ResolvedProvider,
) -> reqwest::Result<reqwest::Response> {
    let provider = match resolved.config.protocol {
        ProviderProtocol::OpenAiCompatible => "openai_compatible",
        ProviderProtocol::Anthropic => "anthropic",
    };
    crate::telemetry::send_with(builder, |span| {
        span.record("gen_ai.provider.name", provider);
        span.record("gen_ai.request.model", resolved.model.as_str());
    })
    .await
}

/// A transport error, with a timeout told apart.
fn transport_error(e: reqwest::Error) -> AiCallError {
    if e.is_timeout() {
        AiCallError::Timeout
    } else {
        AiCallError::Transport(e.to_string())
    }
}

/// Pass a 2xx response through; log anything else with the provider's own
/// explanation and turn it into an [`AiCallError`].
async fn check_status(
    response: reqwest::Response,
    operation: &str,
    resolved: &ResolvedProvider,
) -> Result<reqwest::Response, AiCallError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    log_provider_failure(operation, resolved, status.as_u16(), &body);
    Err(match status.as_u16() {
        401 | 403 => AiCallError::Unauthorized,
        429 => AiCallError::RateLimited,
        other => AiCallError::Provider {
            status: other,
            detail: provider_error_excerpt(&body, resolved.api_key.as_deref())
                .chars()
                .take(ERROR_DETAIL_MAX)
                .collect(),
        },
    })
}

/// The `(prompt_hash, profile_surface)` a call records: the SHA 256 of the
/// system message `request` carries, as lowercase hex, and the surface the
/// caller speaks for. `None` for a caller with no profile surface: the prompt
/// of a plugin or a background job is not traced.
fn prompt_trace(caller: &AiCaller, request: &ChatRequest) -> Option<(String, String)> {
    use sha2::{Digest, Sha256};
    let surface = caller.profile_surface.clone()?;
    let system = request.messages.iter().find_map(|message| match message {
        ChatMessage::System(text) => Some(text),
        _ => None,
    })?;
    Some((hex::encode(Sha256::digest(system.as_bytes())), surface))
}

/// A `usage` count from an OpenAI-compatible response, zero when absent.
fn usage_u32(json: &serde_json::Value, key: &str) -> u32 {
    json["usage"][key]
        .as_u64()
        .unwrap_or(0)
        .min(u64::from(u32::MAX)) as u32
}

/// Write one `ai_usage_log` row for a completed call and return its cost
/// estimate. A failed write is logged, never silently dropped, and never fails
/// the call: the answer has already been paid for.
#[allow(clippy::too_many_arguments)]
async fn record_call(
    budgets: &AiTokenBudgetService,
    db: &PgPool,
    caller: &AiCaller,
    provider_id: &str,
    requested_model: &str,
    op: AiOperationType,
    served_model: &str,
    (prompt_tokens, completion_tokens, total_tokens): (u32, u32, u32),
    latency_ms: u64,
    trace: Option<(String, String)>,
) -> Option<f64> {
    let clamp = |n: u32| n.min(i32::MAX as u32) as i32;
    let cost_estimate = budgets
        .estimate_call_cost(
            requested_model,
            served_model,
            i64::from(prompt_tokens),
            i64::from(completion_tokens),
        )
        .await;
    let entry = UsageLogEntry {
        user_id: caller.user_id(),
        plugin_name: caller.source.clone(),
        provider_id: provider_id.to_string(),
        operation: op.to_string(),
        model: served_model.to_string(),
        prompt_tokens: clamp(prompt_tokens),
        completion_tokens: clamp(completion_tokens),
        total_tokens: clamp(total_tokens),
        latency_ms: latency_ms.min(i64::MAX as u64) as i64,
        cost_estimate,
    };
    if let Err(e) = budgets.record_usage_traced(db, entry, trace).await {
        tracing::warn!(
            error = %e,
            source = %caller.source,
            provider = %provider_id,
            "failed to record AI usage"
        );
    }
    cost_estimate
}

/// One budget check's answer: `(allowed, action on limit, used, limit)`.
type BudgetVerdict = (bool, BudgetAction, f64, f64);

/// Exact loopback base URLs a test has allowed past the send-time check.
static TEST_LOOPBACK_PROVIDERS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Allow one loopback provider URL past the send-time base URL check.
///
/// `pub` but `#[doc(hidden)]` solely for tests, in this crate and in
/// `tests/`, that drive the real send path against a local stand-in provider
/// (the scripted provider calls it for every server it starts). Nothing in
/// production calls it, no configuration reaches it, and it accepts only an
/// `http://127.0.0.1:<port>` URL, exactly: every other private address, and
/// every other loopback URL, is still refused.
///
/// # Panics
///
/// Panics if `base_url` is not `http://127.0.0.1:<port>`.
#[doc(hidden)]
pub fn allow_loopback_provider_for_tests(base_url: &str) {
    let parsed = url::Url::parse(base_url).ok();
    let is_loopback_literal = parsed.as_ref().is_some_and(|u| {
        u.scheme() == "http"
            && u.host() == Some(url::Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
            && u.port().is_some()
    });
    assert!(
        is_loopback_literal,
        "only an http://127.0.0.1:<port> URL may be allowed, got {base_url}"
    );
    TEST_LOOPBACK_PROVIDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(base_url.trim_end_matches('/').to_string());
}

fn loopback_allowed_for_tests(base_url: &str) -> bool {
    TEST_LOOPBACK_PROVIDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(base_url.trim_end_matches('/'))
}

/// Whether a provider of the current site may have this address, asked when
/// one is saved, tested and sent to: [`validate_base_url`], `https` on a hosted
/// site, but for a loopback stand-in a test allowed by name.
pub fn check_provider_address(base_url: &str) -> Result<(), String> {
    check_address(base_url, crate::tenant_scope::job_tenant().is_some())
}

/// [`check_provider_address`] for a hosted site, or for any other.
fn check_address(base_url: &str, hosted: bool) -> Result<(), String> {
    if loopback_allowed_for_tests(base_url) {
        return Ok(());
    }
    validate_base_url(base_url)?;
    if hosted && !url::Url::parse(base_url).is_ok_and(|url| url.scheme() == "https") {
        return Err("The base URL must start with https://.".to_string());
    }
    Ok(())
}

/// Why a provider names an environment variable it may not.
pub const SITE_ENV_REFUSED: &str =
    "A site's provider keeps its key here, not in the server's environment. Enter the key instead.";

/// Whether a hosted site may have this provider: its key is one the site
/// stored, never the name of an environment variable of the server's (whose
/// value is the network's), and its address is `https`.
fn check_site_provider(config: &AiProviderConfig) -> Result<(), String> {
    if !config.api_key_env.is_empty() {
        return Err(SITE_ENV_REFUSED.to_string());
    }
    check_address(&config.base_url, true)
}

/// Refuse an `ai_providers` value a hosted site may not store, naming the
/// provider: asked of every write of a site's row
/// (`SiteConfig::set_in`), whatever wrote it.
pub(crate) fn check_site_providers(value: &serde_json::Value) -> Result<()> {
    let providers: Vec<AiProviderConfig> =
        serde_json::from_value(value.clone()).context("failed to parse ai_providers config")?;
    for provider in &providers {
        if let Err(problem) = check_site_provider(provider) {
            anyhow::bail!("AI provider '{}' was not saved: {problem}", provider.label);
        }
    }
    Ok(())
}

/// Result of a connection test against a provider endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionTestResult {
    /// Policy refusal when the probe was disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<super::ai_switch::AiDisabled>,
    /// Whether the connection test succeeded.
    pub success: bool,
    /// Human-readable result message.
    pub message: String,
    /// Round-trip latency in milliseconds.
    pub latency_ms: u64,
}

// Site config keys
const CONFIG_KEY_PROVIDERS: &str = "ai_providers";
const CONFIG_KEY_DEFAULTS: &str = "ai_defaults";
const CONFIG_KEY_TIMEOUTS: &str = "ai_timeouts";

/// Default outbound timeout for request-scoped (web/user) AI calls, seconds.
/// Effectively unchanged from the former fixed 10s client timeout (P11c / D-43).
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 10;
/// Default outbound timeout for background AI calls, seconds (P11c / D-43).
/// Larger than request-scoped to accommodate legitimately slow analyze-class
/// work, and comfortably under the 150s background epoch budget.
const DEFAULT_BACKGROUND_TIMEOUT_SECS: u64 = 90;
/// Hard ceiling on any resolved provider timeout, seconds: the 150s background
/// epoch budget. A `site_config` value can never push the HTTP timeout past the
/// CPU deadline that would kill the plugin anyway (P11c / D-43).
const MAX_TIMEOUT_SECS: u64 = 150;
/// Default circuit-breaker failure window (seconds) for a per-operation breaker
/// when the config specifies no override — matches the pre-P11c breaker window.
const DEFAULT_BREAKER_WINDOW_SECS: u64 = 120;
/// Upper bound on a configured breaker window (seconds). Unlike a request
/// timeout, a failure-counting window may legitimately exceed the epoch budget,
/// but is still bounded to keep the value sane.
const MAX_BREAKER_WINDOW_SECS: u64 = 3600;

fn default_request_timeout_secs() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_SECS
}
fn default_background_timeout_secs() -> u64 {
    DEFAULT_BACKGROUND_TIMEOUT_SECS
}

/// Configurable AI provider timeouts (P11c / D-43), persisted in `site_config`
/// under `ai_timeouts` and read per request.
///
/// Replaces the former single hard-coded 10s client timeout with **per-operation
/// and per-provider** timeouts. Two independent cuts bound an AI call: the
/// **epoch deadline** bounds plugin CPU (150s background), and this **provider
/// timeout** bounds the outbound HTTP call — both apply and the tighter wins.
/// Every resolved timeout is clamped to `[1, MAX_TIMEOUT_SECS]` so a config value
/// can never exceed the background epoch budget.
///
/// Because the values are read from `site_config` on each call, changes take
/// effect on the next request with no rebuild or restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiTimeoutConfig {
    /// Default timeout for request-scoped (web/user) operations, seconds.
    #[serde(default = "default_request_timeout_secs")]
    pub request_default_secs: u64,
    /// Default timeout for background (cron / queue-worker principal) operations,
    /// seconds.
    #[serde(default = "default_background_timeout_secs")]
    pub background_default_secs: u64,
    /// Per-operation timeout overrides keyed by the snake_case operation name
    /// (`"chat"`, `"embedding"`, …). Overrides the request/background default.
    #[serde(default)]
    pub per_operation_secs: HashMap<String, u64>,
    /// Per-provider timeout overrides keyed by provider id. The most specific
    /// override — wins over a per-operation value.
    #[serde(default)]
    pub per_provider_secs: HashMap<String, u64>,
    /// Per-operation circuit-breaker failure-window overrides, seconds, so a
    /// legitimately slow operation class carries a wider window than fast ops and
    /// does not trip a breaker sized for fast calls.
    #[serde(default)]
    pub breaker_window_secs: HashMap<String, u64>,
}

impl Default for AiTimeoutConfig {
    fn default() -> Self {
        Self {
            request_default_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
            background_default_secs: DEFAULT_BACKGROUND_TIMEOUT_SECS,
            per_operation_secs: HashMap::new(),
            per_provider_secs: HashMap::new(),
            breaker_window_secs: HashMap::new(),
        }
    }
}

impl AiTimeoutConfig {
    /// Resolve the outbound HTTP timeout for a call.
    ///
    /// Precedence (most specific wins): per-provider → per-operation →
    /// (background|request) default. The result is clamped to
    /// `[1, MAX_TIMEOUT_SECS]`.
    pub fn resolve_timeout(
        &self,
        operation: &str,
        provider_id: &str,
        is_background: bool,
    ) -> Duration {
        let mut secs = if is_background {
            self.background_default_secs
        } else {
            self.request_default_secs
        };
        if let Some(&v) = self.per_operation_secs.get(operation) {
            secs = v;
        }
        if let Some(&v) = self.per_provider_secs.get(provider_id) {
            secs = v;
        }
        Duration::from_secs(secs.clamp(1, MAX_TIMEOUT_SECS))
    }

    /// Resolve the circuit-breaker failure window for an operation class, clamped
    /// to `[1, MAX_BREAKER_WINDOW_SECS]`.
    pub fn resolve_breaker_window(&self, operation: &str) -> Duration {
        let secs = self
            .breaker_window_secs
            .get(operation)
            .copied()
            .unwrap_or(DEFAULT_BREAKER_WINDOW_SECS);
        Duration::from_secs(secs.clamp(1, MAX_BREAKER_WINDOW_SECS))
    }
}

/// Maximum characters of text sent to an embeddings endpoint in a single
/// request.
///
/// A crude proxy for the provider's token ceiling — `text-embedding-3-*` caps
/// at 8,191 tokens, and ~24,000 chars (≈ ~6k tokens at ~4 chars/token) stays
/// safely under it for typical prose. Over-budget input is truncated with a
/// warning rather than rejected, so an oversized item is still indexed on its
/// leading content instead of being silently dropped (the embedding provider
/// would otherwise reject the whole request, leaving the item unsearchable),
/// and unbounded outbound payloads — a cost/DoS surface — are bounded.
///
/// A single conservative constant keeps 1.0 simple; it can be promoted to
/// per-provider config later if deployments use models with very different
/// limits.
pub(crate) const EMBEDDING_INPUT_MAX_CHARS: usize = 24_000;

/// Environment variable names that must never be used as API key references.
///
/// These contain sensitive process configuration (database credentials,
/// session secrets, etc.) that could be exfiltrated via SSRF if sent as
/// auth headers to an attacker-controlled `base_url`.
const DENIED_ENV_VARS: &[&str] = &[
    "DATABASE_URL",
    "REDIS_URL",
    "JWT_SECRET",
    "SMTP_PASSWORD",
    "SMTP_USERNAME",
    "SMTP_HOST",
    "SECRET_KEY",
    "SESSION_SECRET",
    "COOKIE_SECRET",
    "ARGON2_SECRET",
    "ENCRYPTION_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];

// =============================================================================
// Validation
// =============================================================================

/// Validate that an environment variable name is safe for use as an API key
/// reference.
///
/// Rules:
/// - Must match `^[A-Z][A-Z0-9_]*$` (uppercase letters, digits, underscores).
/// - Must not be in the denylist of sensitive system variables.
/// - Empty string is allowed (means "no API key").
pub fn validate_env_var_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Ok(());
    }

    // Format check: uppercase letters, digits, underscores only
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    if !first.is_ascii_uppercase() {
        return Err(
            "Environment variable name must start with an uppercase letter (A-Z).".to_string(),
        );
    }
    if !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        return Err(
            "Environment variable name must contain only uppercase letters, digits, and underscores."
                .to_string(),
        );
    }

    // Denylist check
    let upper = name.to_ascii_uppercase();
    if DENIED_ENV_VARS
        .iter()
        .any(|d| d.eq_ignore_ascii_case(&upper))
    {
        return Err(format!(
            "'{name}' is a reserved system variable and cannot be used as an API key reference."
        ));
    }

    Ok(())
}

/// Validate that a base URL is safe for outbound requests (SSRF prevention).
///
/// Rules:
/// - Must parse as a valid URL.
/// - Scheme must be `http` or `https`.
/// - Host must not resolve to a private, loopback, or link-local IP range.
pub fn validate_base_url(url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("URL scheme must be http or https, got '{other}'.")),
    }

    // Classify the host `url` already parsed. Re-parsing `host_str()` cannot
    // see an IPv6 literal, because that form keeps its brackets.
    let Some(host) = parsed.host() else {
        return Err("URL must include a host.".to_string());
    };

    let blocked_address =
        "URL must not target private, loopback, or link-local addresses.".to_string();

    match host {
        url::Host::Ipv4(v4) => {
            if is_disallowed_ip(IpAddr::V4(v4)) {
                return Err(blocked_address);
            }
        }
        url::Host::Ipv6(v6) => {
            if is_disallowed_ip(IpAddr::V6(v6)) {
                return Err(blocked_address);
            }
        }
        url::Host::Domain(name) => {
            // Block well-known local hostnames. This list is deliberately
            // narrower than the plugin fence's: a `.internal` or `.local` name
            // passes this string check. The address behind the name is
            // checked when the request connects: the provider client is built
            // from `hardened_outbound_builder()`, whose resolver refuses the
            // connection if the name resolves to any address `net_policy`
            // refuses (private, loopback, link-local and the other reserved
            // ranges).
            if name == "localhost" || name.ends_with(".localhost") {
                return Err(blocked_address);
            }

            // Check for common metadata endpoint hostnames
            if name == "metadata.google.internal" || name == "metadata.google.com" {
                return Err("URL must not target cloud metadata services.".to_string());
            }
        }
    }

    Ok(())
}

// =============================================================================
// Service
// =============================================================================

/// Service for managing AI provider configurations.
pub struct AiProviderService {
    switch: Arc<super::ai_switch::AiSwitch>,
    db: PgPool,
    http: reqwest::Client,
    /// Serializes read-modify-write operations on `site_config` rows to
    /// prevent lost updates from concurrent admin requests.
    write_lock: Mutex<()>,
    /// Circuit breakers for the connection-test / connectivity-probe path, by
    /// site. The network's is what the metrics endpoint reports
    /// (`circuit_breaker()`).
    test_breakers: std::sync::Mutex<HashMap<uuid::Uuid, Arc<CircuitBreaker>>>,
    /// Per-operation circuit breakers for the outbound AI request path
    /// (P11c / D-43). Keyed by site, so one site's failing provider never opens
    /// another's, and by operation `config_key`, each lazily created with
    /// that operation's configured failure window, so a legitimately slow
    /// analyze-class call does not trip a breaker sized for fast decide calls.
    generate_breakers: std::sync::Mutex<HashMap<(uuid::Uuid, String), Arc<CircuitBreaker>>>,
    /// Budget checks and usage recording for every send.
    budgets: AiTokenBudgetService,
    /// Seals and opens stored keys. `None` without `ENCRYPTION_KEY`: then no
    /// key can be stored, and one stored earlier cannot be used.
    secret_box: Option<Arc<SecretBox>>,
}

impl AiProviderService {
    /// Create a new AI provider service.
    ///
    /// # Panics
    ///
    /// Panics if the SSRF-hardened HTTP client fails to build (TLS backend
    /// init) or the operator setting is invalid. This is fail-closed: AI requests must never silently go out on
    /// an unhardened client.
    #[allow(clippy::expect_used)] // This legacy constructor cannot propagate invalid startup configuration.
    pub fn new(db: PgPool) -> Self {
        Self::from_env(db).expect("TROVATO_AI must specify a valid operator setting")
    }

    /// An explicitly enabled site for transport tests without a database.
    #[cfg(test)]
    pub(crate) fn enabled_fixture(db: PgPool) -> Self {
        let mut service = Self::new(db);
        if let Some(switch) = Arc::get_mut(&mut service.switch) {
            switch.fixture = Some(Default::default());
        }
        service
    }

    /// Construct a service with the immutable startup setting.
    pub fn from_env(db: PgPool) -> Result<Self> {
        let operator = super::ai_switch::operator_setting()?;
        let service = Self::with_operator(db, operator)?;
        static LOG: std::sync::Once = std::sync::Once::new();
        LOG.call_once(|| tracing::info!(operator, "loaded TROVATO_AI"));
        Ok(service)
    }

    /// Construct a service with a specified operator setting.
    pub fn with_operator(db: PgPool, operator: &str) -> Result<Self> {
        let switch = Arc::new(super::ai_switch::AiSwitch::new(db.clone(), operator)?);
        // The client-level timeout is the request-scoped default and the backstop
        // for any path that does not set a per-request timeout (embedding,
        // connection test). The AI request path overrides it per request with the
        // per-operation / per-provider timeout resolved from `ai_timeouts`
        // (P11c / D-43); a `RequestBuilder::timeout` overrides this default.
        //
        // Built from the shared SSRF-hardened builder, so every AI send path
        // (chat, streaming chat, tool calling, embeddings, the connection test
        // and the plugin `ai-request` call, all of which take this client from
        // `http()`) gets the resolve-time address check and per-hop redirect
        // revalidation that plugin HTTP has. Fail-closed: a build failure must
        // never fall back to an unhardened default client.
        #[allow(clippy::expect_used)]
        let http = crate::host::http::hardened_outbound_builder()
            .timeout(Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS))
            .build()
            .expect("SSRF-hardened AI provider HTTP client must build");
        Ok(Self {
            switch,
            http,
            write_lock: Mutex::new(()),
            test_breakers: std::sync::Mutex::new(HashMap::new()),
            generate_breakers: std::sync::Mutex::new(HashMap::new()),
            budgets: AiTokenBudgetService::new(db.clone()),
            secret_box: None,
            db,
        })
    }

    /// The same service, able to store and use sealed keys.
    pub fn with_secret_box(mut self, secret_box: Option<Arc<SecretBox>>) -> Self {
        self.secret_box = secret_box;
        self
    }

    /// Whether this server can store a key, that is whether its operator set
    /// `ENCRYPTION_KEY`.
    pub fn can_store_keys(&self) -> bool {
        self.secret_box.is_some()
    }

    /// The site whose providers and keys this call reads and writes: a hosted
    /// site's own on its host and in its jobs, the network's everywhere else.
    /// There is no fallback from one to the other, and this is the one place
    /// it is decided.
    fn site(&self) -> uuid::Uuid {
        crate::tenant_scope::write_tenant()
    }

    /// Check whether this site permits work for a feature.
    pub async fn ai_allowed(
        &self,
        feature: super::ai_switch::AiFeature,
    ) -> Result<(), super::ai_switch::AiDisabled> {
        self.switch.check(Some(feature), "feature").await
    }

    pub(crate) async fn global_refusal(&self) -> Option<super::ai_switch::AiDisabled> {
        self.switch.peek(None).await
    }

    pub(crate) async fn import_switch(&self, config: super::ai_switch::SwitchConfig) -> Result<()> {
        let actor = format!(
            "config import {}",
            std::env::var("USER").unwrap_or_else(|_| "operator".into())
        );
        self.switch.import(config, &actor).await
    }

    /// Persist an audited switch change.
    pub async fn set_ai_off(
        &self,
        off: bool,
        feature: Option<super::ai_switch::AiFeature>,
        actor: &str,
        reason: &str,
    ) -> Result<()> {
        self.switch.update(off, feature, actor, reason).await
    }

    /// Report effective policy without recording a refusal warning.
    pub async fn ai_status(&self) -> super::ai_switch::SwitchStatus {
        self.switch.status().await
    }

    /// The effective refusal for `feature`, if any, without recording a
    /// warning: for an interface deciding whether to show a control.
    pub async fn ai_refusal(
        &self,
        feature: super::ai_switch::AiFeature,
    ) -> Option<super::ai_switch::AiDisabled> {
        self.switch.peek(Some(feature)).await
    }

    /// Whether an interface should offer a control for `feature`: the switch
    /// allows it, and a hosted site has a provider of its own to answer it.
    pub async fn ai_offered(&self, feature: super::ai_switch::AiFeature) -> bool {
        if self.switch.peek(Some(feature)).await.is_some() {
            return false;
        }
        self.switch
            .site()
            .await
            .is_ok_and(|policy| policy.can_serve(feature))
    }

    /// The settings deciding for the current site, `None` when they cannot be
    /// read, which refuses everything.
    pub(crate) async fn switch_policy(&self) -> Option<super::ai_switch::SitePolicy> {
        self.switch
            .site()
            .await
            .map_err(|e| tracing::warn!(error = %e, "could not read the AI switch"))
            .ok()
    }

    /// The effective policy and the restrictions in force, for stored settings
    /// the caller has already read (`None` when they do not parse), so a page
    /// that loaded the site settings asks no second question.
    pub(crate) fn switch_view(
        &self,
        policy: Option<&super::ai_switch::SitePolicy>,
    ) -> (
        super::ai_switch::SwitchStatus,
        Vec<super::ai_switch::OffNotice>,
    ) {
        (self.switch.status_of(policy), self.switch.notices(policy))
    }

    /// Whether the operator setting covers `feature`, or all AI for `None`:
    /// nothing a site administrator does can change what it covers.
    pub fn operator_covers(&self, feature: Option<super::ai_switch::AiFeature>) -> bool {
        self.switch.operator_covers(feature)
    }

    /// The current site's connection-test circuit breaker, made on first use.
    /// Monitoring runs outside any site, so it reads the network's.
    pub fn circuit_breaker(&self) -> Arc<CircuitBreaker> {
        let mut map = self.test_breakers.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(map.entry(self.site()).or_insert_with(|| {
            Arc::new(CircuitBreaker::new(
                "ai_provider",
                BreakerConfig {
                    failure_threshold: 3,
                    recovery_timeout: Duration::from_secs(60),
                    failure_window: Duration::from_secs(DEFAULT_BREAKER_WINDOW_SECS),
                },
            ))
        }))
    }

    /// Get (creating on first use) the current site's per-operation circuit
    /// breaker for the outbound AI request path (P11c / D-43).
    ///
    /// The breaker is created once per operation `config_key` with the supplied
    /// failure `window`; the threshold (3) and recovery (60s) match the
    /// connection breaker. Because creation is lazy and one-time, a later config
    /// change to an operation's window applies to breakers created afterward (and
    /// on restart) — existing breakers keep their window, which is acceptable for
    /// a failure-counting window.
    pub fn breaker_for_operation(&self, op_key: &str, window: Duration) -> Arc<CircuitBreaker> {
        let mut map = self
            .generate_breakers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry((self.site(), op_key.to_string()))
                .or_insert_with(|| {
                    Arc::new(CircuitBreaker::new(
                        format!("ai_provider:{op_key}"),
                        BreakerConfig {
                            failure_threshold: 3,
                            recovery_timeout: Duration::from_secs(60),
                            failure_window: window,
                        },
                    ))
                }),
        )
    }

    /// The state of the current site's per-operation breakers, by operation
    /// key, for the metrics gauge, which reads the network's. An operation whose breaker has not been created yet has
    /// made no call on this server, so it reads `closed`.
    pub fn operation_breaker_states(&self) -> Vec<(&'static str, &'static str)> {
        let map = self
            .generate_breakers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let site = self.site();
        AiOperationType::ALL
            .iter()
            .map(|op| {
                let key = op.config_key();
                let state = map
                    .get(&(site, key.to_string()))
                    .map_or("closed", |b| b.state_name());
                (key, state)
            })
            .collect()
    }

    /// Read the AI timeout configuration (P11c / D-43) from `site_config`,
    /// falling back to defaults when unset. Read per request, so config changes
    /// take effect without a rebuild.
    pub async fn get_timeout_config(&self) -> Result<AiTimeoutConfig> {
        let value = SiteConfig::get_own_here(&self.db, CONFIG_KEY_TIMEOUTS)
            .await
            .context("failed to read ai_timeouts config")?;
        match value {
            Some(v) => serde_json::from_value(v).context("failed to parse ai_timeouts config"),
            None => Ok(AiTimeoutConfig::default()),
        }
    }

    /// Persist the AI timeout configuration (P11c / D-43) to `site_config`.
    pub async fn save_timeout_config(&self, config: &AiTimeoutConfig) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        let value = serde_json::to_value(config).context("failed to serialize ai_timeouts")?;
        SiteConfig::set_here(&self.db, CONFIG_KEY_TIMEOUTS, value)
            .await
            .context("failed to save ai_timeouts config")
    }

    /// Get the shared HTTP client for making outbound requests.
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    // -------------------------------------------------------------------------
    // CRUD
    // -------------------------------------------------------------------------

    /// List all configured providers.
    pub async fn list_providers(&self) -> Result<Vec<AiProviderConfig>> {
        let value = SiteConfig::get_own_here(&self.db, CONFIG_KEY_PROVIDERS)
            .await
            .context("failed to read ai_providers config")?;
        match value {
            Some(v) => serde_json::from_value(v).context("failed to parse ai_providers config"),
            None => Ok(Vec::new()),
        }
    }

    /// Get a single provider by ID.
    pub async fn get_provider(&self, id: &str) -> Result<Option<AiProviderConfig>> {
        let providers = self.list_providers().await?;
        Ok(providers.into_iter().find(|p| p.id == id))
    }

    /// Create or update a provider (upsert by `config.id`), leaving its
    /// stored key as it is: [`Self::save_provider_with_key`].
    pub async fn save_provider(&self, config: AiProviderConfig) -> Result<()> {
        self.save_provider_with_key(config, KeyChange::Keep).await
    }

    /// Create or update a provider (upsert by `config.id`) and change its
    /// stored key, both or neither.
    ///
    /// A provider that names an environment variable has no stored key: one
    /// it had is removed. A kept key whose provider now points at another
    /// server stays unusable rather than being removed, so the provider sends
    /// nothing until the key is entered again, where a provider with no key
    /// at all would be called without one.
    ///
    /// Holds a write lock for the duration to prevent concurrent
    /// read-modify-write races.
    pub async fn save_provider_with_key(
        &self,
        config: AiProviderConfig,
        change: KeyChange,
    ) -> Result<()> {
        let site = self.site();
        let sealed = match &change {
            KeyChange::Set(key) => {
                anyhow::ensure!(
                    config.api_key_env.is_empty(),
                    "a provider has a stored key or an environment variable, not both"
                );
                let secret_box = self
                    .secret_box
                    .as_ref()
                    .context("no key can be stored: ENCRYPTION_KEY is not set")?;
                let origin =
                    provider_origin(&config.base_url).context("the base URL names no server")?;
                Some((
                    secret_box.seal(
                        PROVIDER_KEY_PURPOSE,
                        &provider_key_aad(site, &config.id, &origin),
                        key.0.as_bytes(),
                    ),
                    key.last_four().to_string(),
                    secret_box.key_id(),
                ))
            }
            KeyChange::Keep | KeyChange::Remove => None,
        };
        let id = config.id.clone();
        let removes = change == KeyChange::Remove || !config.api_key_env.is_empty();

        let _guard = self.write_lock.lock().await;

        let mut providers = self.list_providers().await?;

        if let Some(existing) = providers.iter_mut().find(|p| p.id == config.id) {
            *existing = config;
        } else {
            providers.push(config);
        }

        let value = serde_json::to_value(&providers).context("failed to serialize ai_providers")?;
        let mut tx = self.db.begin().await?;
        SiteConfig::set_in(&mut *tx, CONFIG_KEY_PROVIDERS, value, site)
            .await
            .context("failed to save ai_providers config")?;
        if let Some((sealed, last_four, sealed_with)) = &sealed {
            AiProviderKey::put(&mut *tx, site, &id, sealed, last_four, sealed_with).await?;
        } else if removes {
            AiProviderKey::delete(&mut *tx, site, &id).await?;
        }
        tx.commit().await?;
        crate::models::site_config::bump_for_key(CONFIG_KEY_PROVIDERS);
        crate::models::site_config::purge_for_key(CONFIG_KEY_PROVIDERS);
        Ok(())
    }

    /// Delete a provider by ID. Returns `true` if found and removed.
    ///
    /// Its stored key goes with it (`SiteConfig` removes the keys no provider
    /// uses whenever `ai_providers` is written), and so does this provider in
    /// any default assignment.
    /// Both operations are performed under a single write lock.
    pub async fn delete_provider(&self, id: &str) -> Result<bool> {
        let _guard = self.write_lock.lock().await;

        let mut providers = self.list_providers().await?;
        let len_before = providers.len();
        providers.retain(|p| p.id != id);
        let removed = providers.len() < len_before;

        if removed {
            let value =
                serde_json::to_value(&providers).context("failed to serialize ai_providers")?;
            SiteConfig::set_here(&self.db, CONFIG_KEY_PROVIDERS, value)
                .await
                .context("failed to save ai_providers config")?;

            // Clean up defaults that referenced this provider
            let mut defaults = self.get_defaults().await?;
            defaults.defaults.retain(|_, pid| pid != id);
            let dv = serde_json::to_value(&defaults).context("failed to serialize ai_defaults")?;
            SiteConfig::set_here(&self.db, CONFIG_KEY_DEFAULTS, dv)
                .await
                .context("failed to save ai_defaults config")?;
        }

        Ok(removed)
    }

    // -------------------------------------------------------------------------
    // Defaults
    // -------------------------------------------------------------------------

    /// Get the default provider assignments.
    pub async fn get_defaults(&self) -> Result<AiDefaults> {
        let value = SiteConfig::get_own_here(&self.db, CONFIG_KEY_DEFAULTS)
            .await
            .context("failed to read ai_defaults config")?;
        match value {
            Some(v) => serde_json::from_value(v).context("failed to parse ai_defaults config"),
            None => Ok(AiDefaults::default()),
        }
    }

    /// Set the default provider for an operation type.
    pub async fn set_default(&self, op: AiOperationType, provider_id: &str) -> Result<()> {
        let _guard = self.write_lock.lock().await;

        let mut defaults = self.get_defaults().await?;
        defaults.defaults.insert(op, provider_id.to_string());
        let value = serde_json::to_value(&defaults).context("failed to serialize ai_defaults")?;
        SiteConfig::set_here(&self.db, CONFIG_KEY_DEFAULTS, value)
            .await
            .context("failed to save ai_defaults config")
    }

    /// Remove the default provider for an operation type.
    pub async fn remove_default(&self, op: AiOperationType) -> Result<()> {
        let _guard = self.write_lock.lock().await;

        let mut defaults = self.get_defaults().await?;
        defaults.defaults.remove(&op);
        let value = serde_json::to_value(&defaults).context("failed to serialize ai_defaults")?;
        SiteConfig::set_here(&self.db, CONFIG_KEY_DEFAULTS, value)
            .await
            .context("failed to save ai_defaults config")
    }

    /// Save defaults atomically (replaces all defaults at once).
    ///
    /// Used by the admin defaults form to save all assignments in one operation.
    pub async fn save_defaults(&self, defaults: AiDefaults) -> Result<()> {
        let _guard = self.write_lock.lock().await;

        let value = serde_json::to_value(&defaults).context("failed to serialize ai_defaults")?;
        SiteConfig::set_here(&self.db, CONFIG_KEY_DEFAULTS, value)
            .await
            .context("failed to save ai_defaults config")
    }

    // -------------------------------------------------------------------------
    // Resolution
    // -------------------------------------------------------------------------

    /// Resolve a provider for the given operation type.
    ///
    /// If `override_id` is `Some`, that specific provider is used; otherwise
    /// the default for the operation type is looked up.
    ///
    /// Returns `None` if no provider is configured or the provider does not
    /// have a model for the requested operation.
    pub async fn resolve_provider(
        &self,
        op: AiOperationType,
        override_id: Option<&str>,
    ) -> Result<Option<ResolvedProvider>> {
        let provider_id = match override_id {
            Some(id) => id.to_string(),
            None => {
                let defaults = self.get_defaults().await?;
                match defaults.defaults.get(&op) {
                    Some(id) => id.clone(),
                    None => return Ok(None),
                }
            }
        };

        let config = match self.get_provider(&provider_id).await? {
            Some(c) if c.enabled => c,
            _ => return Ok(None),
        };

        if !self.may_use(&config) {
            return Ok(None);
        }

        let model = match config.models.iter().find(|m| m.operation == op) {
            Some(m) => m.model.clone(),
            None => return Ok(None),
        };

        // A provider whose key cannot be read answers as one that is not
        // there: nothing is sent, with a wrong key or with none.
        let Ok(api_key) = self.resolve_api_key(&config).await? else {
            return Ok(None);
        };

        Ok(Some(ResolvedProvider {
            config,
            api_key,
            model,
        }))
    }

    /// Whether the current site may use `config` at all. A hosted site's row
    /// written past every check on saving is refused here, before its key is
    /// looked for: such a provider is not there.
    fn may_use(&self, config: &AiProviderConfig) -> bool {
        if crate::tenant_scope::job_tenant().is_none() {
            return true;
        }
        match check_site_provider(config) {
            Ok(()) => true,
            Err(reason) => {
                tracing::warn!(provider = %config.id, reason = %reason, "a site's AI provider was refused");
                false
            }
        }
    }

    /// The API key `config` is called with, the one place a key is resolved:
    /// every send, the stream, embeddings and the connection test use it.
    ///
    /// An environment variable when the provider names one, else its stored
    /// key, else none (`Ok(Ok(None))`: a server that asks for no key). A
    /// stored key that cannot be opened is [`KeyUnusable`], and the caller
    /// must not call the provider.
    async fn resolve_api_key(
        &self,
        config: &AiProviderConfig,
    ) -> Result<Result<Option<String>, KeyUnusable>> {
        if !config.api_key_env.is_empty() {
            // A site is never given what the server's environment holds.
            if crate::tenant_scope::job_tenant().is_some() {
                return Ok(Err(KeyUnusable));
            }
            return Ok(Ok(std::env::var(&config.api_key_env).ok()));
        }
        let Some(row) = AiProviderKey::find(&self.db, self.site(), &config.id).await? else {
            return Ok(Ok(None));
        };
        let opened = self.open_key(config, &row);
        if opened.is_err() {
            tracing::warn!(
                provider = %config.id,
                "the provider's stored API key cannot be read; it has to be entered again"
            );
        }
        Ok(opened.map(Some))
    }

    /// Open a stored key for the address `config` names now.
    fn open_key(
        &self,
        config: &AiProviderConfig,
        row: &AiProviderKey,
    ) -> Result<String, KeyUnusable> {
        let secret_box = self.secret_box.as_ref().ok_or(KeyUnusable)?;
        let origin = provider_origin(&config.base_url).ok_or(KeyUnusable)?;
        let key = secret_box
            .open(
                PROVIDER_KEY_PURPOSE,
                &provider_key_aad(self.site(), &config.id, &origin),
                &row.sealed,
            )
            .map_err(|_| KeyUnusable)?;
        String::from_utf8(key).map_err(|_| KeyUnusable)
    }

    /// What a screen may say about each provider's key, by provider id.
    pub async fn key_refs(
        &self,
        configs: &[AiProviderConfig],
    ) -> Result<HashMap<String, KeyRefDisplay>> {
        let stored = AiProviderKey::of_site(&self.db, self.site()).await?;
        Ok(configs
            .iter()
            .map(|config| {
                let shown = match stored.get(&config.id) {
                    Some(row) if config.api_key_env.is_empty() => {
                        if self.open_key(config, row).is_ok() {
                            KeyRefDisplay::Stored(row.last_four.clone())
                        } else {
                            KeyRefDisplay::StoredUnusable
                        }
                    }
                    _ => Self::mask_key_ref(config),
                };
                (config.id.clone(), shown)
            })
            .collect())
    }

    /// The masked reference of a provider with no stored key: which
    /// environment variable holds its key (if any) and whether it is
    /// currently set, never the key itself.
    ///
    /// Display text does not belong in a service (B253), so this returns
    /// the env var name and its state rather than English words; the
    /// template turns it into a sentence with `t()`.
    pub fn mask_key_ref(config: &AiProviderConfig) -> KeyRefDisplay {
        if config.api_key_env.is_empty() {
            return KeyRefDisplay::NotConfigured;
        }
        if std::env::var(&config.api_key_env).is_ok() {
            KeyRefDisplay::Set(config.api_key_env.clone())
        } else {
            KeyRefDisplay::NotSet(config.api_key_env.clone())
        }
    }

    // -------------------------------------------------------------------------
    // The send path (B89)
    // -------------------------------------------------------------------------
    //
    // Every AI call the kernel makes, from a route, a job or a plugin, goes out
    // through one of the three methods below. Each one, before anything leaves
    // the process:
    //
    // - checks the provider's base URL with `validate_base_url`, at send time,
    //   because a provider row can reach `site_config` without passing the admin
    //   form and an IP literal never passes through the hardened resolver;
    // - resolves the outbound timeout from `ai_timeouts` for the caller's plane
    //   (request or background), unless the caller's own feature configures one;
    // - goes through the per-operation circuit breaker;
    //
    // and on failure returns an `AiCallError` whose text is safe to show: the
    // provider's own words go to the log through `log_provider_failure`.

    /// The base URL check every send makes.
    fn check_send_url(base_url: &str) -> Result<(), AiCallError> {
        check_provider_address(base_url).map_err(|reason| {
            tracing::warn!(
                base_url = %base_url,
                reason = %reason,
                "AI provider base URL refused at send time"
            );
            AiCallError::BaseUrlRefused
        })
    }

    /// The outbound timeout and the circuit breaker for one call.
    async fn send_guard(
        &self,
        op: AiOperationType,
        resolved: &ResolvedProvider,
        caller: &AiCaller,
        configured: Option<Duration>,
    ) -> (Duration, Arc<CircuitBreaker>) {
        let config = self.get_timeout_config().await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to read AI timeout config, using defaults");
            AiTimeoutConfig::default()
        });
        let op_key = op.config_key();
        let timeout = configured.unwrap_or_else(|| {
            config.resolve_timeout(op_key, &resolved.config.id, caller.background)
        });
        // The circuit breakers stay per server on purpose: each one reacts to
        // the failures this server sees, opens and probes on its own, and
        // sharing them would add a Redis round trip to every AI call to save a
        // few failed requests per server.
        let breaker = self.breaker_for_operation(op_key, config.resolve_breaker_window(op_key));
        (timeout, breaker)
    }

    /// Hold a call to its caller's budget before it is sent.
    ///
    /// A person is held to their per-user or per-role token budget; an
    /// anonymous visitor to the site-level anonymous cap (the `anonymous user`
    /// role's limit, metered over every anonymous call); a plugin's background
    /// call to the plugin's token and currency budgets. The kernel's own work
    /// (indexing embeddings) has no budget. A budget that cannot be read allows
    /// the call, with a warning, as it always has.
    async fn check_budget(
        &self,
        caller: &AiCaller,
        resolved: &ResolvedProvider,
    ) -> Result<(), AiCallError> {
        let provider = resolved.config.id.as_str();
        let checks: Vec<(&str, Result<BudgetVerdict>)> = match caller.principal {
            AiPrincipal::Kernel => return Ok(()),
            AiPrincipal::User(user) => {
                vec![(
                    "token",
                    self.budgets
                        .check_budget(&self.db, user, provider)
                        .await
                        .map(|r| (r.allowed, r.action, r.used as f64, r.limit as f64)),
                )]
            }
            AiPrincipal::Anonymous => {
                vec![(
                    "token",
                    self.budgets
                        .check_anonymous_budget(&self.db, provider)
                        .await
                        .map(|r| (r.allowed, r.action, r.used as f64, r.limit as f64)),
                )]
            }
            AiPrincipal::Plugin => vec![
                (
                    "token",
                    self.budgets
                        .check_plugin_budget(&self.db, &caller.source, provider)
                        .await
                        .map(|r| (r.allowed, r.action, r.used as f64, r.limit as f64)),
                ),
                (
                    "currency",
                    self.budgets
                        .check_plugin_cost_budget(&self.db, &caller.source, provider)
                        .await
                        .map(|r| (r.allowed, r.action, r.used, r.limit)),
                ),
            ],
        };
        for (kind, check) in checks {
            match check {
                Ok((false, BudgetAction::Deny | BudgetAction::Queue, used, limit)) => {
                    tracing::warn!(
                        source = %caller.source,
                        principal = ?caller.principal,
                        provider = %provider,
                        budget = kind,
                        used,
                        limit,
                        "AI budget exceeded"
                    );
                    return Err(AiCallError::BudgetExceeded);
                }
                Ok((false, BudgetAction::Warn, used, limit)) => tracing::warn!(
                    source = %caller.source,
                    principal = ?caller.principal,
                    provider = %provider,
                    budget = kind,
                    used,
                    limit,
                    "AI budget exceeded (warn mode, allowing)"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(
                    error = %e,
                    source = %caller.source,
                    budget = kind,
                    "failed to check AI budget, allowing request"
                ),
            }
        }
        Ok(())
    }

    /// Record one completed call in `ai_usage_log` with the tokens the
    /// provider reported and a cost estimate, and return the estimate.
    ///
    /// Priced on `resolved.model`, the model the call ASKED for, not on
    /// `served_model`, the string the provider reports having served:
    /// Anthropic resolves an alias server side, so a request for
    /// `claude-haiku-4-5` answers as `claude-haiku-4-5-20251001`, which matches
    /// no row in a pricing table keyed by the name the operator configured.
    #[allow(clippy::too_many_arguments)]
    async fn record_usage(
        &self,
        caller: &AiCaller,
        resolved: &ResolvedProvider,
        op: AiOperationType,
        served_model: &str,
        (prompt_tokens, completion_tokens, total_tokens): (u32, u32, u32),
        latency_ms: u64,
        trace: Option<(String, String)>,
    ) -> Option<f64> {
        record_call(
            &self.budgets,
            &self.db,
            caller,
            &resolved.config.id,
            &resolved.model,
            op,
            served_model,
            (prompt_tokens, completion_tokens, total_tokens),
            latency_ms,
            trace,
        )
        .await
    }

    /// Run one chat completion, with or without tools.
    ///
    /// The one non-streaming chat send for the kernel: search expansion,
    /// summaries and follow-ups, the sentiment classifier, the writing
    /// assistant, the AI Assistant's tool-calling turns and a plugin's
    /// `ai-request` all come through here.
    pub async fn chat_once(
        &self,
        resolved: &ResolvedProvider,
        caller: &AiCaller,
        request: &ChatRequest,
    ) -> Result<ChatCompletion, AiCallError> {
        self.switch
            .check(Some(caller.feature(AiOperationType::Chat)), "chat_once")
            .await?;
        Self::check_send_url(&resolved.config.base_url)?;
        self.check_budget(caller, resolved).await?;
        let (timeout, breaker) = self
            .send_guard(AiOperationType::Chat, resolved, caller, request.timeout)
            .await;

        let result = breaker
            .call(|| async {
                let (url, body, headers) = ai_tools::build_chat_request(resolved, request, false);
                let started = Instant::now();
                let response = self
                    .post_json(&url, &body, &headers, timeout, resolved)
                    .await?;
                let response = check_status(response, "chat", resolved).await?;
                let value: serde_json::Value = response.json().await.map_err(|e| {
                    AiCallError::Malformed(format!("unreadable provider response: {e}"))
                })?;
                let mut completion = ai_tools::parse_chat_response(
                    resolved.config.protocol,
                    &value,
                )
                .ok_or_else(|| {
                    AiCallError::Malformed("provider response had no completion in it".into())
                })?;
                completion.latency_ms =
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                if completion.model.is_empty() {
                    completion.model = resolved.model.clone();
                }
                Ok(completion)
            })
            .await;

        let mut completion = match result {
            Ok(completion) => completion,
            Err(crate::circuit_breaker::CircuitBreakerError::Open) => {
                return Err(AiCallError::BreakerOpen);
            }
            Err(crate::circuit_breaker::CircuitBreakerError::ServiceError(e)) => return Err(e),
        };
        completion.cost_estimate = self
            .record_usage(
                caller,
                resolved,
                AiOperationType::Chat,
                &completion.model,
                completion.usage,
                completion.latency_ms,
                prompt_trace(caller, request),
            )
            .await;
        Ok(completion)
    }

    /// Start one streaming chat completion.
    ///
    /// The configured timeout bounds the start: connecting and the provider's
    /// response headers. Once the stream is flowing, each chunk has its own idle
    /// timeout in the stream parser, so a long answer is not cut off at a
    /// timeout sized for a one-shot call. A start that fails counts against the
    /// chat breaker, like any other chat call.
    pub async fn chat_stream(
        &self,
        resolved: &ResolvedProvider,
        caller: &AiCaller,
        request: &ChatRequest,
    ) -> Result<ChatEventStream, AiCallError> {
        self.switch
            .check(Some(caller.feature(AiOperationType::Chat)), "chat_stream")
            .await?;
        Self::check_send_url(&resolved.config.base_url)?;
        self.check_budget(caller, resolved).await?;
        let (timeout, breaker) = self
            .send_guard(AiOperationType::Chat, resolved, caller, request.timeout)
            .await;
        let started = Instant::now();

        let result = breaker
            .call(|| async {
                let (url, body, headers) = ai_tools::build_chat_request(resolved, request, true);
                let mut builder = self
                    .http
                    .post(&url)
                    .header("content-type", "application/json")
                    .body(serde_json::to_string(&body).unwrap_or_default());
                for (name, value) in &headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                let response =
                    match tokio::time::timeout(timeout, send_traced(builder, resolved)).await {
                        Ok(sent) => sent.map_err(transport_error)?,
                        Err(_) => return Err(AiCallError::Timeout),
                    };
                check_status(response, "chat_stream", resolved).await
            })
            .await;

        let response = match result {
            Ok(response) => response,
            Err(crate::circuit_breaker::CircuitBreakerError::Open) => {
                return Err(AiCallError::BreakerOpen);
            }
            Err(crate::circuit_breaker::CircuitBreakerError::ServiceError(e)) => return Err(e),
        };

        let events: ChatEventStream = match resolved.config.protocol {
            ProviderProtocol::OpenAiCompatible => {
                Box::pin(crate::services::ai_chat::parse_openai_stream(response))
            }
            ProviderProtocol::Anthropic => {
                Box::pin(crate::services::ai_chat::parse_anthropic_stream(response))
            }
        };

        // Record the call when the stream reports its usage, which it does in
        // its last event: the token counts do not exist before then.
        let switch = self.switch.clone();
        let budgets = self.budgets.clone();
        let db = self.db.clone();
        let trace = prompt_trace(caller, request);
        let caller = caller.clone();
        let provider_id = resolved.config.id.clone();
        let model = resolved.model.clone();
        // Polled after the request has returned, so it is kept in the scope it
        // was started in: the switch it asks and the usage it records are that
        // site's.
        Ok(Box::pin(crate::tenant_scope::scoped_stream(
            async_stream::stream! {
                use tokio_stream::StreamExt;
                let mut events = events;
                let feature = caller.feature(AiOperationType::Chat);
                let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
                heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                heartbeat.tick().await;
                loop {
                    let event = tokio::select! {
                        event = events.next() => match event { Some(event) => Some(event), None => break },
                        _ = heartbeat.tick() => None,
                    };
                    if switch.check(Some(feature), "chat_stream_chunk").await.is_err() {
                        yield ChatStreamEvent::Error(super::ai_switch::DISABLED_MESSAGE.into());
                        break;
                    }
                    let Some(event) = event else { continue };
                    if let ChatStreamEvent::Done { prompt_tokens, completion_tokens, total_tokens } = &event {
                        record_call(
                            &budgets,
                            &db,
                            &caller,
                            &provider_id,
                            &model,
                            AiOperationType::Chat,
                            &model,
                            (*prompt_tokens, *completion_tokens, *total_tokens),
                            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                            trace.clone(),
                        )
                        .await;
                    }
                    yield event;
                }
            },
        )))
    }

    /// Generate an embedding vector for `text` using the configured
    /// `Embedding` provider.
    ///
    /// Returns `Ok(None)` when no embedding provider is configured, the
    /// provider is disabled, or the provider's protocol exposes no embeddings
    /// API (Anthropic has none). Returns `Err` only on a refused base URL, a
    /// transport, HTTP-status, or response-parse failure once a provider *is*
    /// resolved — callers treat both `None` and `Err` as "no embedding
    /// available" and degrade gracefully (no-match on read, skipped index on
    /// write).
    ///
    /// The resolved model is returned in [`EmbeddingResult`] so that write-time
    /// (index) and read-time (gather `SemanticSimilarity`) callers use the same
    /// model — `item_embeddings` similarity search filters by model.
    pub async fn embed(&self, text: &str, caller: &AiCaller) -> Result<Option<EmbeddingResult>> {
        self.ai_allowed(super::ai_switch::AiFeature::Search).await?;
        let Some(resolved) = self
            .resolve_provider(AiOperationType::Embedding, None)
            .await
            .context("failed to resolve embedding provider")?
        else {
            return Ok(None);
        };

        // Embeddings are only defined for the OpenAI-compatible protocol;
        // Anthropic exposes no embeddings endpoint.
        if resolved.config.protocol != ProviderProtocol::OpenAiCompatible {
            tracing::warn!(
                protocol = %resolved.config.protocol,
                "embedding requested but provider protocol has no embeddings API"
            );
            return Ok(None);
        }

        let result = self
            .embed_with(&resolved, text, caller)
            .await
            .context("embedding request failed")?;
        Ok(Some(result))
    }

    /// Embed `text` with an already resolved provider: the one embedding send,
    /// for the kernel's own indexing and search and a plugin's `ai-request`.
    pub async fn embed_with(
        &self,
        resolved: &ResolvedProvider,
        text: &str,
        caller: &AiCaller,
    ) -> Result<EmbeddingResult, AiCallError> {
        self.switch
            .check(
                Some(caller.feature(AiOperationType::Embedding)),
                "embed_with",
            )
            .await?;
        if resolved.config.protocol != ProviderProtocol::OpenAiCompatible {
            return Err(AiCallError::Unsupported(format!(
                "provider protocol {} exposes no embeddings API",
                resolved.config.protocol
            )));
        }
        Self::check_send_url(&resolved.config.base_url)?;
        self.check_budget(caller, resolved).await?;
        let (timeout, breaker) = self
            .send_guard(AiOperationType::Embedding, resolved, caller, None)
            .await;

        // Cap outbound embedding input. This is the universal choke point —
        // the index path (whole-item text), the read path (query text) and a
        // plugin's input all flow through here. Over-budget input would
        // otherwise be rejected by the provider (silently leaving an item
        // unsearchable) and unbounded payloads are a cost/DoS surface.
        let (input, truncated_from) = cap_embedding_input(text);
        if let Some(original) = truncated_from {
            tracing::warn!(
                original_chars = original,
                capped_chars = EMBEDDING_INPUT_MAX_CHARS,
                "embedding input exceeds budget; truncating before request"
            );
        }
        let url = format!(
            "{}/embeddings",
            resolved.config.base_url.trim_end_matches('/')
        );
        let body = serde_json::json!({
            "model": resolved.model,
            "input": input.as_ref(),
        });
        let mut headers = Vec::new();
        if let Some(ref key) = resolved.api_key {
            headers.push(("authorization".to_string(), format!("Bearer {key}")));
        }

        let result = breaker
            .call(|| async {
                let started = Instant::now();
                let response = self
                    .post_json(&url, &body, &headers, timeout, resolved)
                    .await?;
                let response = check_status(response, "embedding", resolved).await?;
                let json: serde_json::Value = response.json().await.map_err(|e| {
                    AiCallError::Malformed(format!("unreadable embedding response: {e}"))
                })?;
                let vector = parse_embedding_vector(&json)
                    .map_err(|e| AiCallError::Malformed(format!("{e:#}")))?;
                let prompt_tokens = usage_u32(&json, "prompt_tokens");
                let total_tokens = json["usage"]["total_tokens"]
                    .as_u64()
                    .map_or(prompt_tokens, |t| t.min(u64::from(u32::MAX)) as u32);
                Ok(EmbeddingResult {
                    vector,
                    model: resolved.model.clone(),
                    served_model: json["model"]
                        .as_str()
                        .filter(|m| !m.is_empty())
                        .unwrap_or(&resolved.model)
                        .to_string(),
                    prompt_tokens,
                    total_tokens,
                    latency_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    cost_estimate: None,
                })
            })
            .await;

        let mut result = match result {
            Ok(result) => result,
            Err(crate::circuit_breaker::CircuitBreakerError::Open) => {
                return Err(AiCallError::BreakerOpen);
            }
            Err(crate::circuit_breaker::CircuitBreakerError::ServiceError(e)) => return Err(e),
        };
        // An embedding reports input tokens only; there is no completion.
        result.cost_estimate = self
            .record_usage(
                caller,
                resolved,
                AiOperationType::Embedding,
                &result.served_model,
                (result.prompt_tokens, 0, result.total_tokens),
                result.latency_ms,
                None,
            )
            .await;
        Ok(result)
    }

    /// POST a JSON body to a provider with a per-request timeout.
    async fn post_json(
        &self,
        url: &str,
        body: &serde_json::Value,
        headers: &[(String, String)],
        timeout: Duration,
        resolved: &ResolvedProvider,
    ) -> Result<reqwest::Response, AiCallError> {
        let mut builder = self
            .http
            .post(url)
            .timeout(timeout)
            .header("content-type", "application/json")
            .body(serde_json::to_string(body).unwrap_or_default());
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        send_traced(builder, resolved)
            .await
            .map_err(transport_error)
    }

    // -------------------------------------------------------------------------
    // Connection test
    // -------------------------------------------------------------------------

    /// Test the connection to a provider endpoint.
    ///
    /// Both protocols `GET {base_url}/models`, which needs a valid key and is
    /// not billed. Only a 2xx is a success; any other status fails the test,
    /// and the message carries the status and the provider's explanation.
    ///
    /// The message is truncated to [`CONNECTION_TEST_MESSAGE_MAX`] characters.
    pub async fn test_connection(&self, config: &AiProviderConfig) -> ConnectionTestResult {
        if let Err(disabled) = self.switch.check(None, "test_connection").await {
            return ConnectionTestResult {
                success: false,
                message: disabled.to_string(),
                disabled: Some(disabled),
                latency_ms: 0,
            };
        }
        // Validate URL before making any outbound request
        if let Err(msg) = check_provider_address(&config.base_url) {
            return ConnectionTestResult {
                success: false,
                disabled: None,
                message: msg,
                latency_ms: 0,
            };
        }

        let refused = |message: String| ConnectionTestResult {
            success: false,
            disabled: None,
            message,
            latency_ms: 0,
        };
        let api_key = match self.resolve_api_key(config).await {
            Ok(Ok(api_key)) => api_key,
            Ok(Err(unusable)) => return refused(unusable.to_string()),
            Err(e) => {
                tracing::error!(error = %e, "failed to read a provider's stored key");
                return refused("The provider's API key could not be read.".to_string());
            }
        };
        let start = Instant::now();

        // Wrap the provider call with a circuit breaker to prevent cascading
        // failures when an AI provider is down.
        let base_url = config.base_url.clone();
        let protocol = config.protocol;
        let result = self
            .circuit_breaker()
            .call(|| async {
                match protocol {
                    ProviderProtocol::OpenAiCompatible => {
                        self.test_openai_compatible(&base_url, api_key.as_deref())
                            .await
                    }
                    ProviderProtocol::Anthropic => {
                        self.test_anthropic(&base_url, api_key.as_deref()).await
                    }
                }
            })
            .await;

        // Flatten CircuitBreakerError into the same Result shape.
        let result = match result {
            Ok(msg) => Ok(msg),
            Err(crate::circuit_breaker::CircuitBreakerError::Open) => {
                Err(anyhow::anyhow!("AI provider circuit breaker is open"))
            }
            Err(crate::circuit_breaker::CircuitBreakerError::ServiceError(e)) => Err(e),
        };

        let latency_ms = start.elapsed().as_millis() as u64;

        match result {
            Ok(msg) => ConnectionTestResult {
                success: true,
                disabled: None,
                message: truncate(&msg, CONNECTION_TEST_MESSAGE_MAX),
                latency_ms,
            },
            Err(e) => {
                let message = truncate(&e.to_string(), CONNECTION_TEST_MESSAGE_MAX);
                tracing::warn!(
                    provider = %config.id,
                    error = %message,
                    "AI provider connection test failed"
                );
                ConnectionTestResult {
                    success: false,
                    disabled: None,
                    message,
                    latency_ms,
                }
            }
        }
    }

    /// Test an OpenAI-compatible endpoint by listing models.
    async fn test_openai_compatible(
        &self,
        base_url: &str,
        api_key: Option<&str>,
    ) -> Result<String> {
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let mut req = self.http.get(&url);
        if let Some(key) = api_key {
            req = req.bearer_auth(key);
        }
        let resp = crate::telemetry::send(req)
            .await
            .context("request failed")?;
        let status = resp.status();
        if status.is_success() {
            Ok(format!("Connected successfully (HTTP {status})"))
        } else {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("HTTP {status}: {}", provider_error_excerpt(&body, api_key))
        }
    }

    /// Test an Anthropic endpoint by listing models.
    ///
    /// `GET {base_url}/models` needs a valid key and costs nothing, so a 2xx
    /// proves the URL, the network path and the key together. Anything else is
    /// a failure, reported with the provider's own explanation: a 404 here used
    /// to read "Connected successfully", because the test hit the bare base URL
    /// and counted any answer at all as proof.
    async fn test_anthropic(&self, base_url: &str, api_key: Option<&str>) -> Result<String> {
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let mut req = self
            .http
            .get(&url)
            .header("anthropic-version", "2023-06-01");
        if let Some(key) = api_key {
            req = req.header("x-api-key", key);
        }
        let resp = crate::telemetry::send(req)
            .await
            .context("request failed")?;
        let status = resp.status();
        if status.is_success() {
            Ok(format!("Connected successfully (HTTP {status})"))
        } else {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("HTTP {status}: {}", provider_error_excerpt(&body, api_key))
        }
    }
}

/// Extract the first embedding vector from an OpenAI-compatible
/// `/embeddings` response of the shape `{ "data": [ { "embedding": [..] } ] }`.
pub(crate) fn parse_embedding_vector(json: &serde_json::Value) -> Result<Vec<f32>> {
    let arr = json
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|d| d.first())
        .and_then(|e| e.get("embedding"))
        .and_then(|e| e.as_array())
        .context("missing data[0].embedding in embedding response")?;

    let mut vector = Vec::with_capacity(arr.len());
    for v in arr {
        let f = v.as_f64().context("embedding element was not a number")?;
        vector.push(f as f32);
    }
    if vector.is_empty() {
        anyhow::bail!("embedding vector was empty");
    }
    Ok(vector)
}

/// Truncate a string to at most `max` UTF-8 characters.
/// Longest slice of a provider's error body that reaches the log, in characters.
///
/// Long enough for any provider's error object (Anthropic's names the parameter
/// it refused), short enough that a provider answering an HTML error page does
/// not put the whole page in one log line.
pub const PROVIDER_ERROR_BODY_MAX: usize = 1_000;

/// Longest connection test message shown on the admin page, in characters:
/// room for the status line and a provider's error object.
pub const CONNECTION_TEST_MESSAGE_MAX: usize = 500;

/// A provider's error body as it may be logged: trimmed, cut to
/// [`PROVIDER_ERROR_BODY_MAX`] characters, and with the request's own key
/// removed should a provider ever echo it back.
pub fn provider_error_excerpt(body: &str, api_key: Option<&str>) -> String {
    let mut text = body.trim().to_string();
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        text = text.replace(key, "[redacted]");
    }
    truncate(&text, PROVIDER_ERROR_BODY_MAX)
}

/// Log a provider call that came back with a non-2xx status.
///
/// Every outbound AI path calls this before turning the failure into whatever
/// its caller sees, so the log always has the status and the provider's own
/// explanation: a 400 from Anthropic names the parameter it refused, and a log
/// line without that says nothing about why. The request is never logged, so
/// neither is its key.
pub fn log_provider_failure(operation: &str, resolved: &ResolvedProvider, status: u16, body: &str) {
    tracing::warn!(
        operation = %operation,
        provider = %resolved.config.id,
        model = %resolved.model,
        http_status = status,
        body = %provider_error_excerpt(body, resolved.api_key.as_deref()),
        "AI provider call failed"
    );
}

fn truncate(s: &str, max: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= max {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max).collect();
        format!("{truncated}...")
    }
}

/// Cap embedding input to [`EMBEDDING_INPUT_MAX_CHARS`] on a UTF-8 char
/// boundary (no ellipsis — the text is sent verbatim to the provider).
///
/// Returns the (possibly borrowed) input plus `Some(original_char_count)` when
/// truncation occurred so the caller can emit a warning, or `None` when the
/// input was already within budget.
pub(crate) fn cap_embedding_input(text: &str) -> (std::borrow::Cow<'_, str>, Option<usize>) {
    let char_count = text.chars().count();
    if char_count > EMBEDDING_INPUT_MAX_CHARS {
        let capped: String = text.chars().take(EMBEDDING_INPUT_MAX_CHARS).collect();
        (std::borrow::Cow::Owned(capped), Some(char_count))
    } else {
        (std::borrow::Cow::Borrowed(text), None)
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A loopback server that answers every request with `status` and `body`,
    /// and records the paths it was asked for.
    async fn answering(
        status: u16,
        body: &'static str,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let paths: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let seen = paths.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(uri.path().to_string());
                (axum::http::StatusCode::from_u16(status).unwrap(), body)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/v1"), paths)
    }

    fn lazy_service() -> AiProviderService {
        AiProviderService::new(
            sqlx::postgres::PgPool::connect_lazy("postgres://localhost/trovato").unwrap(),
        )
    }

    /// A 404 is a failed connection test, not a successful one.
    ///
    /// The Anthropic test treated any HTTP answer as proof of a working
    /// provider, so a base URL with a typo, or a key that could not reach the
    /// API, reported "Connected successfully (HTTP 404)".
    #[tokio::test]
    async fn the_anthropic_connection_test_fails_on_a_404() {
        let (base, _) = answering(404, r#"{"error":{"message":"b2c: no such route"}}"#).await;
        let result = lazy_service().test_anthropic(&base, Some("sk-test")).await;
        let error = result.expect_err("a 404 must fail the connection test");
        let message = error.to_string();
        assert!(message.contains("404"), "{message}");
        assert!(
            message.contains("b2c: no such route"),
            "says why: {message}"
        );
    }

    /// A 2xx from `{base}/models` is the one answer that passes, on both
    /// protocols, and it is `/models` that is asked: the bare base URL is not
    /// an endpoint and proves nothing.
    #[tokio::test]
    async fn a_2xx_from_models_passes_the_connection_test() {
        let (base, paths) = answering(200, r#"{"data":[]}"#).await;
        let svc = lazy_service();
        let message = svc.test_anthropic(&base, Some("sk-test")).await.unwrap();
        assert!(message.contains("200"), "{message}");
        svc.test_openai_compatible(&base, Some("sk-test"))
            .await
            .unwrap();
        assert_eq!(*paths.lock().unwrap(), vec!["/v1/models", "/v1/models"]);
    }

    /// The logged excerpt is bounded and never carries the request's key.
    #[test]
    fn a_provider_error_excerpt_is_bounded_and_keyless() {
        let excerpt = provider_error_excerpt("  bad key sk-secret-1 here  ", Some("sk-secret-1"));
        assert_eq!(excerpt, "bad key [redacted] here");

        let long = "é".repeat(PROVIDER_ERROR_BODY_MAX + 50);
        let excerpt = provider_error_excerpt(&long, None);
        assert_eq!(excerpt.chars().count(), PROVIDER_ERROR_BODY_MAX + 3);
        assert!(excerpt.ends_with("..."));

        assert_eq!(provider_error_excerpt("body", Some("")), "body");
    }

    /// Any non 2xx fails it, on both protocols, and a 401 says why.
    #[tokio::test]
    async fn every_non_2xx_fails_the_connection_test_on_both_protocols() {
        for status in [401u16, 403, 404, 405, 500] {
            let (base, _) = answering(status, r#"{"error":{"message":"b2c-why"}}"#).await;
            let svc = lazy_service();
            let anthropic = svc.test_anthropic(&base, Some("sk-test")).await;
            assert!(anthropic.is_err(), "anthropic {status} must fail");
            assert!(
                anthropic.unwrap_err().to_string().contains("b2c-why"),
                "anthropic {status} must say why"
            );
            let openai = svc.test_openai_compatible(&base, Some("sk-test")).await;
            assert!(openai.is_err(), "openai {status} must fail");
        }
    }

    // ---- P11c / D-43 timeout + per-operation breaker ----

    #[test]
    fn timeout_defaults_request_and_background() {
        let cfg = AiTimeoutConfig::default();
        // No overrides: request-scoped ~10s, background ~90s.
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-1", false),
            Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS)
        );
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-1", true),
            Duration::from_secs(DEFAULT_BACKGROUND_TIMEOUT_SECS)
        );
    }

    #[test]
    fn timeout_precedence_provider_over_operation_over_default() {
        let mut cfg = AiTimeoutConfig::default();
        cfg.per_operation_secs.insert("chat".to_string(), 45);
        // Operation override beats the (background) default.
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-1", true),
            Duration::from_secs(45)
        );
        // A per-provider override is the most specific and wins over operation.
        cfg.per_provider_secs.insert("prov-1".to_string(), 60);
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-1", true),
            Duration::from_secs(60)
        );
        // A different provider still resolves to the operation override.
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-2", true),
            Duration::from_secs(45)
        );
    }

    #[test]
    fn timeout_clamped_to_epoch_ceiling() {
        let mut cfg = AiTimeoutConfig::default();
        cfg.per_operation_secs.insert("chat".to_string(), 100_000);
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-1", true),
            Duration::from_secs(MAX_TIMEOUT_SECS),
            "a config value can never exceed the 150s background epoch budget"
        );
        // Zero is clamped up to the 1s floor (never an instantaneous timeout).
        cfg.per_operation_secs.insert("chat".to_string(), 0);
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-1", true),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn breaker_window_default_and_override() {
        let mut cfg = AiTimeoutConfig::default();
        assert_eq!(
            cfg.resolve_breaker_window("chat"),
            Duration::from_secs(DEFAULT_BREAKER_WINDOW_SECS)
        );
        cfg.breaker_window_secs.insert("chat".to_string(), 600);
        assert_eq!(cfg.resolve_breaker_window("chat"), Duration::from_secs(600));
        // A window may exceed the timeout ceiling but is still bounded.
        cfg.breaker_window_secs.insert("chat".to_string(), 999_999);
        assert_eq!(
            cfg.resolve_breaker_window("chat"),
            Duration::from_secs(MAX_BREAKER_WINDOW_SECS)
        );
    }

    #[test]
    fn the_caller_is_chosen_by_who_is_acting_never_by_an_id() {
        use crate::tap::UserContext;
        let anonymous = UserContext::anonymous();
        assert_eq!(
            AiCaller::for_context(&anonymous, "x").principal,
            AiPrincipal::Anonymous
        );
        let id = uuid::Uuid::now_v7();
        let person = UserContext::authenticated(id, Vec::new());
        assert_eq!(
            AiCaller::for_context(&person, "x").principal,
            AiPrincipal::User(id)
        );
        // A person whose id is the nil UUID is still a person.
        let nil_person = UserContext::authenticated(uuid::Uuid::nil(), Vec::new());
        assert_eq!(
            AiCaller::for_context(&nil_person, "x").principal,
            AiPrincipal::User(uuid::Uuid::nil())
        );
        let system = UserContext::system(id, Vec::new());
        assert_eq!(
            AiCaller::for_context(&system, "x").principal,
            AiPrincipal::Kernel
        );
        assert_eq!(
            AiCaller::plugin_for(&system, "p").principal,
            AiPrincipal::Plugin
        );
        assert_eq!(
            AiCaller::plugin_for(&anonymous, "p").principal,
            AiPrincipal::Anonymous
        );
    }

    #[test]
    fn every_ai_origin_and_operation_selects_one_feature() {
        use crate::services::ai_switch::AiFeature;
        for origin in KernelAiSource::ALL {
            let (label, feature) = origin.entry();
            let caller = AiCaller::user(uuid::Uuid::now_v7(), label);
            for op in AiOperationType::ALL {
                let expected = match op {
                    AiOperationType::Chat => match origin {
                        KernelAiSource::Assistant => AiFeature::Assistant,
                        KernelAiSource::VisitorChat => AiFeature::VisitorChat,
                        KernelAiSource::WritingAssist | KernelAiSource::Translate => {
                            AiFeature::Generation
                        }
                        KernelAiSource::Search
                        | KernelAiSource::SemanticFilter
                        | KernelAiSource::Sentiment => AiFeature::Search,
                    },
                    AiOperationType::Embedding => AiFeature::Search,
                    AiOperationType::ImageGeneration
                    | AiOperationType::SpeechToText
                    | AiOperationType::TextToSpeech
                    | AiOperationType::Moderation => AiFeature::Generation,
                };
                assert_eq!(caller.feature(*op), expected, "{label} {op:?}");
            }
            assert_eq!(caller.feature(AiOperationType::Chat), feature);
            for plugin in [
                AiCaller::plugin_for(&crate::tap::UserContext::anonymous(), label),
                AiCaller::plugin_background(label),
            ] {
                assert_eq!(plugin.feature(AiOperationType::Chat), AiFeature::Generation);
                assert_eq!(
                    plugin.feature(AiOperationType::Embedding),
                    AiFeature::Search
                );
            }
        }
    }

    /// A caller built from a free form source name would fall through the
    /// feature table to `Generation`. Every production construction of a
    /// kernel side caller must name a constant drawn from [`KernelAiSource`],
    /// so a new caller cannot reach a provider without a row in the table.
    #[test]
    fn every_kernel_caller_source_comes_from_the_feature_table() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rust_files(&root.join("src"), &mut files);
        // Production text only: unit test modules may build callers freely.
        let sources: Vec<String> = files
            .iter()
            .map(|path| {
                let text = std::fs::read_to_string(path).unwrap();
                match text.find("\n#[cfg(test)]\n") {
                    Some(at) => text[..at].to_owned(),
                    None => text,
                }
            })
            .collect();
        let all = sources.concat();
        let defined_from_table = |ident: &str| {
            let needle = format!("const {ident}: &");
            all.match_indices(&needle).any(|(at, _)| {
                let definition = &all[at..];
                let end = definition.find(';').unwrap_or(definition.len());
                definition[..end].contains("KernelAiSource::")
            })
        };
        let mut seen = 0;
        for text in &sources {
            for (constructor, position) in [
                ("user", 1),
                ("for_context", 1),
                ("anonymous", 0),
                ("kernel", 0),
            ] {
                let call = format!("AiCaller::{constructor}(");
                for (at, _) in text.match_indices(&call) {
                    let rest = &text[at + call.len()..];
                    let (mut depth, mut args, mut current) = (0, Vec::new(), String::new());
                    for c in rest.chars() {
                        match c {
                            '(' => depth += 1,
                            ')' if depth == 0 => break,
                            ')' => depth -= 1,
                            ',' if depth == 0 => {
                                args.push(std::mem::take(&mut current));
                                continue;
                            }
                            _ => (),
                        }
                        current.push(c);
                    }
                    args.push(current);
                    let source = args[position].trim();
                    let ident = source.rsplit("::").next().unwrap();
                    assert!(
                        defined_from_table(ident),
                        "AiCaller::{constructor} with source {source} is not a KernelAiSource constant"
                    );
                    seen += 1;
                }
            }
        }
        // The scan finds every construction: seven today (the search route's
        // person and anonymous constructors are one `for_context` call).
        assert!(seen >= 7, "found only {seen} kernel caller constructions");
    }

    #[test]
    fn operation_config_keys_are_snake_case() {
        assert_eq!(AiOperationType::Chat.config_key(), "chat");
        assert_eq!(AiOperationType::Embedding.config_key(), "embedding");
        assert_eq!(
            AiOperationType::ImageGeneration.config_key(),
            "image_generation"
        );
        // The config key must match the serde representation so config authored
        // against the serialized enum lines up with resolution.
        for op in AiOperationType::ALL {
            let serde_name = serde_json::to_value(op).unwrap();
            assert_eq!(serde_name, serde_json::json!(op.config_key()));
        }
    }

    /// A provider service whose database is unreachable: the `ai_timeouts`
    /// read falls back to defaults at once.
    fn offline_service() -> AiProviderService {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://trovato:unused@127.0.0.1:1/unused")
            .expect("a lazy pool never connects here");
        AiProviderService::enabled_fixture(pool)
    }

    fn provider_at(base_url: &str, protocol: ProviderProtocol) -> ResolvedProvider {
        ResolvedProvider {
            config: AiProviderConfig {
                id: "send-path".to_string(),
                label: "Send path".to_string(),
                protocol,
                base_url: base_url.to_string(),
                api_key_env: String::new(),
                models: Vec::new(),
                rate_limit_rpm: 0,
                enabled: true,
            },
            api_key: None,
            model: "m".to_string(),
        }
    }

    /// **B50.** All three sends check the base URL themselves, so a provider
    /// row that reached `site_config` without the admin form cannot send to a
    /// private address: an IP literal never passes through the hardened
    /// resolver, so this check is the only thing that stops it.
    #[tokio::test]
    async fn every_send_refuses_a_private_ip_literal() {
        let service = offline_service();
        let caller = AiCaller::anonymous("test");
        let request = ChatRequest::system_and_user("s", "u", 16);
        for base in [
            "http://10.0.0.1/v1",
            "http://169.254.169.254",
            "http://[::1]:8080",
            "http://127.0.0.1:9",
            "http://localhost:11434/v1",
        ] {
            let provider = provider_at(base, ProviderProtocol::OpenAiCompatible);
            assert!(
                matches!(
                    service.chat_once(&provider, &caller, &request).await,
                    Err(AiCallError::BaseUrlRefused)
                ),
                "chat_once: {base}"
            );
            assert!(
                matches!(
                    service.chat_stream(&provider, &caller, &request).await,
                    Err(AiCallError::BaseUrlRefused)
                ),
                "chat_stream: {base}"
            );
            assert!(
                matches!(
                    service.embed_with(&provider, "text", &caller).await,
                    Err(AiCallError::BaseUrlRefused)
                ),
                "embed_with: {base}"
            );
        }
    }

    /// The test seam lets one exact loopback URL through and nothing else.
    #[test]
    fn the_loopback_test_seam_is_exact() {
        allow_loopback_provider_for_tests("http://127.0.0.1:61234");
        assert!(loopback_allowed_for_tests("http://127.0.0.1:61234/"));
        assert!(!loopback_allowed_for_tests("http://127.0.0.1:61235"));
        assert!(!loopback_allowed_for_tests("http://localhost:61234"));
        assert!(
            std::panic::catch_unwind(|| allow_loopback_provider_for_tests("http://10.0.0.1:80"))
                .is_err(),
            "a non-loopback address is never allowed"
        );
    }

    /// A refused send and an unreachable provider say nothing a person should
    /// not see: no URL, no provider text.
    #[test]
    fn user_messages_carry_no_detail() {
        let errors = [
            AiCallError::BaseUrlRefused,
            AiCallError::Provider {
                status: 500,
                detail: "secret provider text".into(),
            },
            AiCallError::Transport("error sending request for url (http://10.0.0.1/)".into()),
            AiCallError::Malformed("secret".into()),
        ];
        for error in errors {
            let shown = error.user_message();
            assert!(
                !shown.contains("secret") && !shown.contains("10.0.0.1"),
                "{shown}"
            );
        }
        let provider = AiCallError::Provider {
            status: 500,
            detail: "secret provider text".into(),
        };
        assert!(!provider.to_string().contains("secret"), "{provider}");
    }

    #[tokio::test]
    async fn per_operation_breakers_are_distinct_and_open_independently() {
        let svc = AiProviderService::new(
            sqlx::postgres::PgPool::connect_lazy("postgres://localhost/trovato").unwrap(),
        );
        let chat = svc.breaker_for_operation("chat", Duration::from_secs(120));
        let embed = svc.breaker_for_operation("embedding", Duration::from_secs(120));
        // Same key returns the same instance; different keys are distinct.
        assert!(Arc::ptr_eq(
            &chat,
            &svc.breaker_for_operation("chat", Duration::from_secs(120))
        ));
        assert!(!Arc::ptr_eq(&chat, &embed));

        // Genuine repeated failures open the chat breaker (threshold 3)...
        for _ in 0..3 {
            let _: Result<(), _> = chat
                .call(|| async { Err::<(), String>("boom".to_string()) })
                .await;
        }
        assert_eq!(
            chat.state_name(),
            "open",
            "breaker opens on repeated failures"
        );
        // ...without touching the embedding breaker's independent window.
        assert_eq!(embed.state_name(), "closed");
    }

    // ---- truncate ----

    #[test]
    fn truncate_short_string_unchanged() {
        assert_eq!(truncate("hello", 10), "hello");
    }

    #[test]
    fn truncate_exact_length_unchanged() {
        assert_eq!(truncate("hello", 5), "hello");
    }

    #[test]
    fn truncate_long_string_adds_ellipsis() {
        assert_eq!(truncate("hello world", 5), "hello...");
    }

    #[test]
    fn truncate_multibyte_characters() {
        // 3 CJK characters = 9 bytes but 3 chars
        let s = "日本語テスト";
        assert_eq!(truncate(s, 3), "日本語...");
    }

    #[test]
    fn truncate_empty_string() {
        assert_eq!(truncate("", 10), "");
    }

    // ---- cap_embedding_input ----

    #[test]
    fn cap_embedding_input_leaves_under_budget_untouched() {
        let text = "a short embedding input";
        let (input, truncated) = cap_embedding_input(text);
        assert_eq!(input.as_ref(), text);
        assert!(truncated.is_none());
        // Borrowed, not reallocated, when within budget.
        assert!(matches!(input, std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn cap_embedding_input_at_exact_budget_untouched() {
        let text = "x".repeat(EMBEDDING_INPUT_MAX_CHARS);
        let (input, truncated) = cap_embedding_input(&text);
        assert_eq!(input.chars().count(), EMBEDDING_INPUT_MAX_CHARS);
        assert!(truncated.is_none());
    }

    #[test]
    fn cap_embedding_input_caps_over_budget_with_warning_signal() {
        let original = EMBEDDING_INPUT_MAX_CHARS + 500;
        let text = "y".repeat(original);
        let (input, truncated) = cap_embedding_input(&text);
        assert_eq!(input.chars().count(), EMBEDDING_INPUT_MAX_CHARS);
        assert_eq!(truncated, Some(original));
    }

    #[test]
    fn cap_embedding_input_truncates_on_char_boundary() {
        // Multibyte chars must not be split mid-codepoint.
        let text = "✓".repeat(EMBEDDING_INPUT_MAX_CHARS + 10);
        let (input, truncated) = cap_embedding_input(&text);
        assert_eq!(input.chars().count(), EMBEDDING_INPUT_MAX_CHARS);
        assert!(truncated.is_some());
        // Round-trips as valid UTF-8 (no panic / no replacement chars).
        assert!(input.chars().all(|c| c == '✓'));
    }

    // ---- parse_embedding_vector ----

    #[test]
    fn parse_embedding_vector_extracts_first() {
        let json = serde_json::json!({
            "data": [
                { "embedding": [0.1, 0.2, 0.3] },
                { "embedding": [9.0, 9.0, 9.0] }
            ],
            "model": "text-embedding-3-small"
        });
        let v = parse_embedding_vector(&json).unwrap();
        assert_eq!(v.len(), 3);
        assert!((v[0] - 0.1).abs() < 1e-6);
        assert!((v[2] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn parse_embedding_vector_rejects_missing() {
        let json = serde_json::json!({ "data": [] });
        assert!(parse_embedding_vector(&json).is_err());
        let json = serde_json::json!({ "object": "list" });
        assert!(parse_embedding_vector(&json).is_err());
    }

    #[test]
    fn parse_embedding_vector_rejects_empty_vector() {
        let json = serde_json::json!({ "data": [ { "embedding": [] } ] });
        assert!(parse_embedding_vector(&json).is_err());
    }

    // ---- validate_env_var_name ----

    #[test]
    fn env_var_empty_is_ok() {
        assert!(validate_env_var_name("").is_ok());
    }

    #[test]
    fn env_var_valid_names() {
        assert!(validate_env_var_name("OPENAI_API_KEY").is_ok());
        assert!(validate_env_var_name("ANTHROPIC_KEY").is_ok());
        assert!(validate_env_var_name("MY_KEY_123").is_ok());
        assert!(validate_env_var_name("X").is_ok());
    }

    #[test]
    fn env_var_rejects_lowercase() {
        assert!(validate_env_var_name("openai_key").is_err());
    }

    #[test]
    fn env_var_rejects_starts_with_digit() {
        assert!(validate_env_var_name("123KEY").is_err());
    }

    #[test]
    fn env_var_rejects_special_chars() {
        assert!(validate_env_var_name("KEY-NAME").is_err());
        assert!(validate_env_var_name("KEY.NAME").is_err());
    }

    #[test]
    fn env_var_rejects_denied_names() {
        assert!(validate_env_var_name("DATABASE_URL").is_err());
        assert!(validate_env_var_name("JWT_SECRET").is_err());
        assert!(validate_env_var_name("SMTP_PASSWORD").is_err());
    }

    // ---- validate_base_url ----

    #[test]
    fn base_url_valid_https() {
        assert!(validate_base_url("https://api.openai.com/v1").is_ok());
    }

    #[test]
    fn base_url_valid_http() {
        assert!(validate_base_url("http://localhost:11434/v1").is_err()); // localhost is blocked
        assert!(validate_base_url("http://ollama.example.com/v1").is_ok());
    }

    #[test]
    fn base_url_rejects_non_http_schemes() {
        assert!(validate_base_url("ftp://example.com").is_err());
        assert!(validate_base_url("file:///etc/passwd").is_err());
        assert!(validate_base_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn base_url_rejects_private_ips() {
        assert!(validate_base_url("http://127.0.0.1/v1").is_err());
        assert!(validate_base_url("http://10.0.0.1/v1").is_err());
        assert!(validate_base_url("http://192.168.1.1/v1").is_err());
        assert!(validate_base_url("http://172.16.0.1/v1").is_err());
        assert!(validate_base_url("http://169.254.169.254/latest").is_err());
    }

    /// The bracketed IPv6 forms. `host_str()` keeps the brackets, so none of
    /// these ever reached the address check: an administrator URL (or anything
    /// that could set one) pointed straight at a loopback sidecar.
    #[test]
    fn base_url_rejects_ipv6_literals() {
        for blocked in [
            "http://[::1]/v1",
            "http://[::1]:8080/v1",
            "http://[fd00::1]/v1",
            "http://[fe80::1]/v1",
            "http://[::ffff:127.0.0.1]/v1",
            "http://[::ffff:169.254.169.254]/latest",
        ] {
            assert!(
                validate_base_url(blocked).is_err(),
                "expected {blocked} to be rejected"
            );
        }
    }

    /// A public IPv6 literal still works: the fix checks IPv6, it does not ban it.
    #[test]
    fn base_url_allows_public_ipv6_literals() {
        assert!(validate_base_url("https://[2606:4700:4700::1111]/v1").is_ok());
    }

    /// The ranges only the plugin fence used to block are blocked here too, now
    /// that both sides share one list.
    #[test]
    fn base_url_rejects_the_ranges_this_copy_used_to_miss() {
        for blocked in [
            "http://100.64.0.1/v1",      // carrier-grade NAT
            "http://255.255.255.255/v1", // broadcast
            "http://224.0.0.1/v1",       // multicast
            "http://198.18.0.1/v1",      // benchmarking
            "http://192.0.0.1/v1",       // IETF protocol assignments
        ] {
            assert!(
                validate_base_url(blocked).is_err(),
                "expected {blocked} to be rejected"
            );
        }
    }

    /// A `.internal` or `.local` name passes this string check: the hostname
    /// list is deliberately narrower than the plugin fence's. The address
    /// behind the name is checked when the request connects, where the provider
    /// client's hardened resolver refuses the connection if the name resolves to
    /// an address `net_policy` refuses (so a name pointing at a private or
    /// loopback model server is refused there). Pinning the string rule in a
    /// test so the narrower list is not "fixed" into the plugin fence's by a
    /// later reader.
    #[test]
    fn base_url_allows_internal_hostnames_deliberately() {
        assert!(validate_base_url("http://ollama.internal/v1").is_ok());
        assert!(validate_base_url("http://ollama.local/v1").is_ok());
    }

    #[test]
    fn base_url_rejects_cloud_metadata() {
        assert!(validate_base_url("http://metadata.google.internal/v1").is_err());
    }

    #[test]
    fn base_url_rejects_garbage() {
        assert!(validate_base_url("not-a-url").is_err());
    }

    // ---- the shared address policy, as this file reaches it ----

    #[test]
    fn private_ip_detection() {
        assert!(is_disallowed_ip("127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("10.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("192.168.1.1".parse().unwrap()));
        assert!(is_disallowed_ip("172.16.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("169.254.1.1".parse().unwrap()));
        assert!(is_disallowed_ip("::1".parse().unwrap()));
        assert!(!is_disallowed_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_disallowed_ip("1.1.1.1".parse().unwrap()));
    }

    // ---- serde roundtrips ----

    #[test]
    fn ai_operation_type_serde_roundtrip() {
        for op in AiOperationType::ALL {
            let json = serde_json::to_value(op).unwrap();
            let back: AiOperationType = serde_json::from_value(json).unwrap();
            assert_eq!(*op, back);
        }
    }

    #[test]
    fn provider_protocol_serde_roundtrip() {
        let protos = [
            ProviderProtocol::OpenAiCompatible,
            ProviderProtocol::Anthropic,
        ];
        for p in protos {
            let json = serde_json::to_value(p).unwrap();
            let back: ProviderProtocol = serde_json::from_value(json).unwrap();
            assert_eq!(p, back);
        }
    }

    #[test]
    fn ai_defaults_serde_roundtrip() {
        let mut defaults = AiDefaults::default();
        defaults
            .defaults
            .insert(AiOperationType::Chat, "provider-1".to_string());
        defaults
            .defaults
            .insert(AiOperationType::Embedding, "provider-2".to_string());

        let json = serde_json::to_value(&defaults).unwrap();
        let back: AiDefaults = serde_json::from_value(json).unwrap();
        assert_eq!(back.defaults.len(), 2);
        assert_eq!(back.defaults[&AiOperationType::Chat], "provider-1");
        assert_eq!(back.defaults[&AiOperationType::Embedding], "provider-2");
    }

    #[test]
    fn ai_provider_config_serde_roundtrip() {
        let config = AiProviderConfig {
            id: "test-id".to_string(),
            label: "Test Provider".to_string(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.example.com/v1".to_string(),
            api_key_env: "TEST_API_KEY".to_string(),
            models: vec![OperationModel {
                operation: AiOperationType::Chat,
                model: "gpt-4o".to_string(),
            }],
            rate_limit_rpm: 60,
            enabled: true,
        };

        let json = serde_json::to_value(&config).unwrap();
        let back: AiProviderConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.id, "test-id");
        assert_eq!(back.models.len(), 1);
        assert_eq!(back.models[0].model, "gpt-4o");
    }

    // ---- mask_key_ref ----

    #[test]
    fn a_provider_key_is_checked_and_never_printed() {
        let key = ProviderKey::parse("  sk-live-0123456789abcd\n").unwrap();
        assert_eq!(key.last_four(), "abcd");
        assert!(!format!("{key:?} {:?}", KeyChange::Set(key.clone())).contains("sk-live"));
        assert_eq!(ProviderKey::parse("ollama").unwrap().last_four(), "");
        for bad in ["", "   ", "sk two", "sk-\u{e9}", "sk\r\nx-evil: 1"] {
            assert!(ProviderKey::parse(bad).is_err(), "{bad:?}");
        }
        assert!(ProviderKey::parse(&"k".repeat(PROVIDER_KEY_MAX + 1)).is_err());
    }

    #[test]
    fn what_a_key_is_bound_to_reads_one_way_only() {
        let site = uuid::Uuid::from_u128(1);
        let aad = provider_key_aad(site, "ab", "https://x:443");
        assert_ne!(aad, provider_key_aad(site, "a", "bhttps://x:443"));
        assert_ne!(
            aad,
            provider_key_aad(uuid::Uuid::from_u128(2), "ab", "https://x:443")
        );
        assert!(same_origin("https://X.example/v1", "https://x.example:443"));
        assert!(!same_origin("https://x.example", "http://x.example"));
        assert!(!same_origin("not a url", "not a url"));
    }

    #[test]
    fn mask_key_ref_empty_env() {
        let config = AiProviderConfig {
            id: String::new(),
            label: String::new(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: String::new(),
            api_key_env: String::new(),
            models: vec![],
            rate_limit_rpm: 0,
            enabled: false,
        };
        assert_eq!(
            AiProviderService::mask_key_ref(&config),
            KeyRefDisplay::NotConfigured
        );
    }

    #[test]
    fn mask_key_ref_with_unset_var() {
        let config = AiProviderConfig {
            id: String::new(),
            label: String::new(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: String::new(),
            api_key_env: "VERY_UNLIKELY_UNSET_VAR_XYZ_12345".to_string(),
            models: vec![],
            rate_limit_rpm: 0,
            enabled: false,
        };
        assert_eq!(
            AiProviderService::mask_key_ref(&config),
            KeyRefDisplay::NotSet("VERY_UNLIKELY_UNSET_VAR_XYZ_12345".to_string())
        );
    }

    #[test]
    fn mask_key_ref_with_set_var() {
        let var = "VERY_UNLIKELY_SET_VAR_XYZ_67890";
        let mut guard = trovato_test_utils::env::EnvGuard::new();
        guard.set(var, "shh");
        let config = AiProviderConfig {
            id: String::new(),
            label: String::new(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: String::new(),
            api_key_env: var.to_string(),
            models: vec![],
            rate_limit_rpm: 0,
            enabled: false,
        };
        assert_eq!(
            AiProviderService::mask_key_ref(&config),
            KeyRefDisplay::Set(var.to_string())
        );
    }
}
