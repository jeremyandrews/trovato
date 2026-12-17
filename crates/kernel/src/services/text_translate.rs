//! The `text.translate` slot (B319, `docs/design/slots.md`).
//!
//! An editor on a translation form presses "Prefill with machine translation"
//! and the texts of the item they may see are translated by one provider: the
//! site's AI provider (the built in provider, through the one AI send path) or
//! the plugin the operator chose with `SLOT_TEXT_TRANSLATE`. Both are held to
//! one contract: a [`TextTranslateRequest`] in, exactly one translation per
//! text, in order, out. The kernel never fills a form from part of an answer,
//! and nothing here saves anything.
//!
//! The slot has mode `one`, so there is no fall over: any failure is shown to
//! the editor, who can try again.

use trovato_sdk::types::{
    TEXT_TRANSLATE_MAX_BYTES, TEXT_TRANSLATE_MAX_TEXTS, TEXT_TRANSLATE_REQUEST_VERSION,
    TextTranslateRequest, TextTranslateResponse, TextTranslateText,
};

use crate::services::ai_provider::{
    AiCallError, AiCaller, AiOperationType, ChatRequest, KernelAiSource, ResolvedProvider,
};
use crate::services::ai_switch::AiFeature;
use crate::slots::{self, Provider};
use crate::state::AppState;
use crate::tap::{DispatchOutcome, RequestState, UserContext};

/// What the usage log records the built in provider's calls as.
pub const USAGE_SOURCE: &str = KernelAiSource::Translate.entry().0;

/// The most tokens one batch's answer may use.
const MAX_ANSWER_TOKENS: u32 = 8192;

/// The most bytes of text the built in provider sends in one request. The
/// contract allows 128 KiB, but a model's answer is as long as its input and is
/// cut off at [`MAX_ANSWER_TOKENS`]; a cut off answer is not a JSON array, so a
/// larger batch would fail for good. A text over this goes alone.
const BUILTIN_BATCH_BYTES: usize = 12 * 1024;

/// The system prompt of the built in provider.
const SYSTEM_PROMPT: &str = "You are a translation engine. The user message is a JSON array of \
objects, each with a \"format\" (\"plain\" or \"html\") and a \"text\". Translate each text from \
{source} to {target}. In an \"html\" text keep every HTML tag and attribute exactly as given and \
translate only the text between the tags. Translate nothing else, and add nothing. Answer with \
only a JSON array of strings: one translation per input object, the same length and in the same \
order as the input.";

/// What a successful translation hands back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// One translation per requested text, in order.
    pub texts: Vec<String>,
    /// The provider that produced them, as the form's note names it.
    pub provider: String,
    /// The model, for the built in provider.
    pub model: Option<String>,
}

/// Why a translation was not made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TranslateError {
    /// No provider is configured for the slot.
    #[error("no translation provider is configured")]
    Unavailable,
    /// The editor's token budget is spent.
    #[error("The AI usage limit for this period has been reached.")]
    Budget,
    /// The provider failed or answered unusably. The text is safe to show.
    #[error("{0}")]
    Failed(String),
}

/// The generic words shown for any provider failure.
const FAILED: &str =
    "The translation provider could not translate this item. Nothing was changed; try again.";

/// Whether the built in provider has an AI provider to use: one enabled, with a
/// chat model.
pub async fn builtin_available(state: &AppState) -> bool {
    // The AI switch (B409): translation is generated text, so the `generation`
    // feature (or all AI) being off hides the action; `chat_once` enforces it too.
    if state
        .ai_providers()
        .ai_refusal(AiFeature::Generation)
        .await
        .is_some()
    {
        return false;
    }
    matches!(
        state
            .ai_providers()
            .resolve_provider(AiOperationType::Chat, None)
            .await,
        Ok(Some(_))
    )
}

/// The provider the operator chose for the slot.
fn chosen(state: &AppState) -> Provider {
    state
        .slots()
        .providers(slots::TEXT_TRANSLATE)
        .first()
        .cloned()
        .unwrap_or(Provider::Builtin)
}

/// Whether the machine translation action is offered at all: the built in
/// provider needs an AI provider, a plugin provider is always there (the
/// startup check has proven it is installed and enabled).
pub async fn available(state: &AppState) -> bool {
    match chosen(state) {
        Provider::Builtin => builtin_available(state).await,
        Provider::Plugin(_) => true,
    }
}

/// Whether the provider the operator chose is the built in one, which is held
/// to the `use ai` permission and the editor's token budget.
pub fn uses_ai(state: &AppState) -> bool {
    chosen(state) == Provider::Builtin
}

/// Bytes of a request that are not texts: the version, the language codes and
/// the JSON punctuation around the list. A batch is cut so the whole request,
/// not just its texts, stays within [`TEXT_TRANSLATE_MAX_BYTES`].
const ENVELOPE_BYTES: usize = 1024;

/// The bytes `text` takes on the wire: its JSON encoding, with the quotes and
/// escapes, and the comma that follows it.
fn wire_size(text: &TextTranslateText) -> usize {
    serde_json::to_string(text).map_or(usize::MAX, |s| s.len().saturating_add(1))
}

/// Cut `texts` into requests of at most 50 texts and 128 KiB on the wire, in
/// order.
///
/// # Errors
///
/// A single text that no request can hold.
pub fn batches(
    texts: &[TextTranslateText],
    max_bytes: usize,
) -> Result<Vec<Vec<TextTranslateText>>, TranslateError> {
    let contract = TEXT_TRANSLATE_MAX_BYTES - ENVELOPE_BYTES;
    let limit = max_bytes
        .min(TEXT_TRANSLATE_MAX_BYTES)
        .saturating_sub(ENVELOPE_BYTES);
    let mut out: Vec<Vec<TextTranslateText>> = Vec::new();
    let mut current: Vec<TextTranslateText> = Vec::new();
    let mut bytes = 0usize;
    for text in texts {
        let size = wire_size(text);
        if size > contract {
            return Err(TranslateError::Failed(
                "One of the texts is too long to translate in one piece.".to_string(),
            ));
        }
        if !current.is_empty()
            && (current.len() >= TEXT_TRANSLATE_MAX_TEXTS || bytes.saturating_add(size) > limit)
        {
            out.push(std::mem::take(&mut current));
            bytes = 0;
        }
        bytes += size;
        current.push(text.clone());
    }
    if !current.is_empty() {
        out.push(current);
    }
    Ok(out)
}

/// Read the built in provider's answer: a JSON array of exactly `expected`
/// strings, and nothing else. Anything other is a failure, never a partial
/// fill.
///
/// # Errors
///
/// A text that is not a JSON array of strings of the expected length.
pub fn parse_answer(answer: &str, expected: usize) -> Result<Vec<String>, String> {
    let texts: Vec<String> = serde_json::from_str(answer.trim())
        .map_err(|e| format!("the answer is not a JSON array of strings: {e}"))?;
    if texts.len() != expected {
        return Err(format!(
            "the answer has {} texts, expected {expected}",
            texts.len()
        ));
    }
    Ok(texts)
}

/// Translate `texts` from `source` to `target` for `user`, with the provider
/// the operator chose, in batches. All or nothing.
///
/// The caller has already checked the permissions (`translate content`, and
/// `use ai` for the built in provider) and chosen `texts` from the item the
/// editor may see; this is the one place the texts leave the kernel.
///
/// # Errors
///
/// [`TranslateError`]: no provider, a spent budget, or any failure.
pub async fn translate(
    state: &AppState,
    user: &UserContext,
    source: &str,
    target: &str,
    texts: &[TextTranslateText],
) -> Result<Draft, TranslateError> {
    let max_bytes = if uses_ai(state) {
        BUILTIN_BATCH_BYTES
    } else {
        TEXT_TRANSLATE_MAX_BYTES
    };
    let batches = batches(texts, max_bytes)?;
    match chosen(state) {
        Provider::Builtin => {
            let Ok(Some(resolved)) = state
                .ai_providers()
                .resolve_provider(AiOperationType::Chat, None)
                .await
            else {
                return Err(TranslateError::Unavailable);
            };
            let mut out = Vec::with_capacity(texts.len());
            for batch in &batches {
                out.extend(builtin_batch(state, user, &resolved, source, target, batch).await?);
            }
            Ok(Draft {
                texts: out,
                provider: resolved.config.label.clone(),
                model: Some(resolved.model.clone()),
            })
        }
        Provider::Plugin(name) => {
            let mut out = Vec::with_capacity(texts.len());
            for batch in &batches {
                out.extend(plugin_batch(state, user, &name, source, target, batch).await?);
            }
            Ok(Draft {
                texts: out,
                provider: format!("plugin {name}"),
                model: None,
            })
        }
    }
}

/// One batch through the AI send path, charged to `user`.
async fn builtin_batch(
    state: &AppState,
    user: &UserContext,
    resolved: &ResolvedProvider,
    source: &str,
    target: &str,
    batch: &[TextTranslateText],
) -> Result<Vec<String>, TranslateError> {
    let system = SYSTEM_PROMPT
        .replace("{source}", source)
        .replace("{target}", target);
    let input: Vec<serde_json::Value> = batch
        .iter()
        .map(|t| serde_json::json!({"format": t.format, "text": t.text}))
        .collect();
    let input =
        serde_json::to_string(&input).map_err(|_| TranslateError::Failed(FAILED.to_string()))?;
    // No temperature: current Claude models answer 400 to a hard coded one.
    let request = ChatRequest::system_and_user(&system, &input, MAX_ANSWER_TOKENS);
    let caller = AiCaller::for_context(user, USAGE_SOURCE);
    let completion = match state
        .ai_providers()
        .chat_once(resolved, &caller, &request)
        .await
    {
        Ok(completion) => completion,
        Err(AiCallError::BudgetExceeded) => return Err(TranslateError::Budget),
        Err(AiCallError::Disabled(_)) => {
            return Err(TranslateError::Failed(
                "AI is turned off for this site, so nothing was translated.".to_string(),
            ));
        }
        Err(e) => {
            tracing::warn!(error = %e, "translation request failed");
            return Err(TranslateError::Failed(FAILED.to_string()));
        }
    };
    parse_answer(&completion.text.unwrap_or_default(), batch.len()).map_err(|why| {
        tracing::warn!(%why, "translation answer refused");
        TranslateError::Failed(FAILED.to_string())
    })
}

/// One batch through the chosen plugin's slot tap.
async fn plugin_batch(
    state: &AppState,
    user: &UserContext,
    plugin: &str,
    source: &str,
    target: &str,
    batch: &[TextTranslateText],
) -> Result<Vec<String>, TranslateError> {
    let failed = |why: &str| {
        tracing::warn!(plugin, %why, "translation plugin failed");
        TranslateError::Failed(FAILED.to_string())
    };
    let request = TextTranslateRequest {
        v: TEXT_TRANSLATE_REQUEST_VERSION,
        source: source.to_string(),
        target: target.to_string(),
        texts: batch.to_vec(),
    };
    let input = serde_json::to_string(&request).map_err(|e| failed(&e.to_string()))?;
    // The slot's tap comes from the registry; a slot missing from it is a
    // fault to show, not a name to guess.
    let Some(tap) = slots::slot(slots::TEXT_TRANSLATE).map(|s| s.tap) else {
        return Err(failed("the slot is not registered"));
    };
    let request_state = RequestState::new(user.clone(), state.tap_services().clone());
    let outcome = state
        .tap_dispatcher()
        .dispatch_to_plugin_outcome(tap, &input, plugin, request_state)
        .await;
    let output = match outcome {
        DispatchOutcome::Ok(result) => result.output,
        DispatchOutcome::NoHandler => return Err(failed("does not implement the tap")),
        DispatchOutcome::CpuExhausted => return Err(failed("ran out of its CPU budget")),
        DispatchOutcome::WallClockExceeded => return Err(failed("ran past its time limit")),
        DispatchOutcome::Failed(e) => return Err(failed(&format!("failed: {e}"))),
    };
    read_plugin_answer(&output, batch.len()).map_err(|why| failed(&why))
}

/// Read a plugin's answer: exactly `expected` translated texts. The reason a
/// refusal gives is for the log, so it never carries the plugin's own error
/// message, which may echo the item's text.
///
/// # Errors
///
/// An error answer, an unreadable one, or one of the wrong length.
pub fn read_plugin_answer(output: &str, expected: usize) -> Result<Vec<String>, String> {
    match serde_json::from_str::<TextTranslateResponse>(output) {
        Ok(TextTranslateResponse::Translated { texts }) if texts.len() == expected => Ok(texts),
        Ok(TextTranslateResponse::Translated { texts }) => {
            Err(format!("answered {} texts for {expected}", texts.len()))
        }
        Ok(TextTranslateResponse::Error { message }) => Err(format!(
            "reported an error ({} bytes of message)",
            message.len()
        )),
        Err(e) => Err(format!("unreadable answer: {e}")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn text(s: &str) -> TextTranslateText {
        TextTranslateText {
            text: s.to_string(),
            format: "plain".to_string(),
        }
    }

    #[test]
    fn a_batch_holds_at_most_fifty_texts() {
        let texts: Vec<_> = (0..120).map(|i| text(&i.to_string())).collect();
        let b = batches(&texts, TEXT_TRANSLATE_MAX_BYTES).unwrap();
        assert_eq!(b.iter().map(Vec::len).collect::<Vec<_>>(), vec![50, 50, 20]);
        let flat: Vec<_> = b.into_iter().flatten().collect();
        assert_eq!(flat, texts, "order is kept");
    }

    #[test]
    fn a_batch_holds_at_most_128_kib() {
        let big = "x".repeat(100 * 1024);
        let b = batches(
            &[text(&big), text(&big), text("tail")],
            TEXT_TRANSLATE_MAX_BYTES,
        )
        .unwrap();
        assert_eq!(b.iter().map(Vec::len).collect::<Vec<_>>(), vec![1, 2]);
        assert!(
            batches(
                &[text(&"x".repeat(TEXT_TRANSLATE_MAX_BYTES + 1))],
                TEXT_TRANSLATE_MAX_BYTES
            )
            .is_err()
        );
    }

    #[test]
    fn no_texts_make_no_batches() {
        assert!(batches(&[], TEXT_TRANSLATE_MAX_BYTES).unwrap().is_empty());
    }

    #[test]
    fn the_built_in_provider_sends_smaller_batches_than_the_contract_allows() {
        let five_kib = "x".repeat(5 * 1024);
        let texts: Vec<_> = (0..4).map(|_| text(&five_kib)).collect();
        let b = batches(&texts, BUILTIN_BATCH_BYTES).unwrap();
        assert_eq!(b.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 2]);
        // A text over the batch size but within the contract goes alone.
        let big = text(&"y".repeat(20 * 1024));
        let b = batches(&[text("a"), big, text("b")], BUILTIN_BATCH_BYTES).unwrap();
        assert_eq!(b.iter().map(Vec::len).collect::<Vec<_>>(), vec![1, 1, 1]);
    }

    #[test]
    fn the_answer_is_a_json_array_of_the_expected_length_or_nothing() {
        assert_eq!(parse_answer(r#" ["a","b"] "#, 2).unwrap(), vec!["a", "b"]);
        assert!(parse_answer(r#"["a"]"#, 2).is_err(), "too short");
        assert!(parse_answer(r#"["a","b","c"]"#, 2).is_err(), "too long");
        assert!(parse_answer("```json\n[\"a\"]\n```", 1).is_err(), "fenced");
        assert!(parse_answer(r#"{"a":1}"#, 1).is_err(), "not an array");
        assert!(parse_answer(r#"["a", 1]"#, 2).is_err(), "not strings");
        assert!(parse_answer("Sure! [\"a\"]", 1).is_err(), "prose");
    }

    #[test]
    fn a_request_stays_within_128_kib_on_the_wire() {
        // Quotes and control characters double in size once encoded; the whole
        // request, envelope included, must still fit.
        let heavy = TextTranslateText {
            text: "\"\n".repeat(30 * 1024),
            format: "html".to_string(),
        };
        let texts = vec![heavy.clone(), heavy.clone(), heavy.clone(), heavy];
        for batch in batches(&texts, TEXT_TRANSLATE_MAX_BYTES).unwrap() {
            let wire = serde_json::to_string(&TextTranslateRequest {
                v: TEXT_TRANSLATE_REQUEST_VERSION,
                source: "en".to_string(),
                target: "it".to_string(),
                texts: batch,
            })
            .unwrap();
            assert!(
                wire.len() <= TEXT_TRANSLATE_MAX_BYTES,
                "{} bytes",
                wire.len()
            );
        }
        let one = text(&"x".repeat(TEXT_TRANSLATE_MAX_BYTES - 10));
        assert!(batches(&[one], TEXT_TRANSLATE_MAX_BYTES).is_err());
    }

    #[test]
    fn a_plugin_error_message_does_not_reach_the_reason() {
        let answer = r#"{"result":"error","message":"rejected: SECRET-MARKER"}"#;
        let why = read_plugin_answer(answer, 1).unwrap_err();
        assert!(!why.contains("SECRET-MARKER"), "{why}");
        assert_eq!(
            read_plugin_answer(r#"{"result":"translated","texts":["a"]}"#, 1).unwrap(),
            vec!["a"]
        );
    }
}
