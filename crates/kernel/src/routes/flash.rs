//! Status messages shown once, on the next page a visitor sees (B85b).
//!
//! A handler that has just done something (saved a form, deleted an item)
//! and redirects calls [`set`]. The next page rendered for that session takes
//! the messages ([`take`]) and shows them in its `messages` block: a front end
//! page through [`super::helpers::inject_site_context`], an admin page through
//! [`super::helpers::render_admin_template`]. Shown once: taking them clears
//! them.
//!
//! Before this every admin screen kept its own session key (`pathauto_flash`,
//! `content_admin_flash` and nineteen more), each with its own read and clear
//! code, and nothing outside the admin could set a message at all. Now there is
//! one key and these two functions; a plugin sets one through
//! `ApiResponse::messages`.
//!
//! A message is a [`UiMessage`]: kept as its English source and placeholder
//! values, and translated when it is shown, in the language of the page that
//! shows it.
//!
//! In a template each entry of `messages` has `type` (`status`, `warning` or
//! `error`), `text` (the message translated, as plain text) and `html` (the
//! same, escaped, with the message's link when it has one). It also carries the
//! [`UiMessage`] fields, so `{{ t_message(m=message) }}` renders it in the
//! language of the admin page.

use serde::{Deserialize, Serialize};
use tower_sessions::Session;

use crate::i18n::UiMessage;
use crate::services::locale::LocaleService;

/// The one session key every message is kept under until it is shown.
pub const SESSION_KEY: &str = "messages";

/// The most messages kept for one session. A form posted over and over
/// without a page between does not grow the session without end.
const MAX_MESSAGES: usize = 20;

/// How a message is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Something was done ("Done:" on an admin page).
    Status,
    /// Done, with something to look at.
    Warning,
    /// Something failed or nothing was done (an alert, "Error:").
    Error,
}

impl Level {
    /// The level a plugin names, `status` for anything it does not.
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "error" => Self::Error,
            "warning" => Self::Warning,
            _ => Self::Status,
        }
    }
}

/// One message waiting to be shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// How it is shown.
    #[serde(rename = "type")]
    pub level: Level,
    /// What it says.
    #[serde(flatten)]
    pub message: UiMessage,
}

/// Keep `text` to show, at `level`, on the next page this session renders.
///
/// The same message set twice before a page shows it is shown once. A failure
/// to write the session is logged, not returned: a lost status message is not
/// a reason to fail the request that did the work.
pub async fn set(session: &Session, level: Level, text: impl Into<UiMessage>) {
    let mut message = text.into();
    // A message built with `UiMessage::error` is an error whatever level it
    // was set at; `kind` is what `t_message` reads to show one.
    let level = if message.kind.as_deref() == Some("error") {
        Level::Error
    } else {
        level
    };
    message.kind = (level == Level::Error).then(|| "error".to_string());
    let entry = Message { level, message };
    let mut waiting = stored(session).await;
    if waiting.contains(&entry) {
        return;
    }
    if waiting.len() >= MAX_MESSAGES {
        waiting.remove(0);
    }
    waiting.push(entry);
    if let Err(e) = session.insert(SESSION_KEY, &waiting).await {
        tracing::warn!(error = %e, "failed to keep a status message in the session");
    }
}

/// The messages waiting for this session, removed from it: whoever takes them
/// shows them.
pub async fn take(session: &Session) -> Vec<Message> {
    let waiting = stored(session).await;
    if !waiting.is_empty()
        && let Err(e) = session.remove_value(SESSION_KEY).await
    {
        tracing::warn!(error = %e, "failed to clear status messages from the session");
    }
    waiting
}

/// The messages waiting, left in place. A value the session holds under the
/// key that is not a message list (a session written by an older build) reads
/// as none.
async fn stored(session: &Session) -> Vec<Message> {
    session
        .get::<Vec<Message>>(SESSION_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Take this session's messages and add them to the context's `messages`,
/// after any the route put there itself, translated into `lang`.
pub(crate) async fn take_into(
    session: &Session,
    context: &mut tera::Context,
    locale: Option<&LocaleService>,
    lang: &str,
) {
    let taken = take(session).await;
    let mut messages: Vec<serde_json::Value> = context
        .get("messages")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    if taken.is_empty() && context.contains_key("messages") {
        return;
    }
    messages.extend(taken.iter().map(|m| for_template(m, locale, lang)));
    context.insert("messages", &messages);
}

/// One message as a template sees it: `type`, `text`, `html` and the
/// [`UiMessage`] fields.
pub fn for_template(
    message: &Message,
    locale: Option<&LocaleService>,
    lang: &str,
) -> serde_json::Value {
    let mut value = serde_json::to_value(message).unwrap_or_default();
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "text".to_string(),
            message.message.text(locale, lang).into(),
        );
        object.insert(
            "html".to_string(),
            message.message.html(locale, lang).into(),
        );
    }
    value
}

tokio::task_local! {
    /// The session of the request being handled, for a render that is not
    /// handed it ([`super::helpers::render_admin_template`]), and the
    /// address of that request when it is a GET (its path and query), the
    /// page a stage switch returns to (`routes::stage_ui`). Set for every
    /// request by [`crate::middleware::scope_theme`]: one scope for both, as
    /// every scope a request runs in adds to its future's depth.
    static REQUEST_SESSION: (Option<Session>, Option<String>);
}

/// Run `f`, a request, with its session (if it has one) where
/// `take_for_request` finds it, and `target`, its path and query when it is
/// a GET, where [`request_target`] does.
pub async fn scope_request<F: std::future::Future>(
    session: Option<Session>,
    target: Option<String>,
    f: F,
) -> F::Output {
    REQUEST_SESSION.scope((session, target), f).await
}

/// The session of the request being handled, outside a request none.
pub(crate) fn request_session() -> Option<Session> {
    REQUEST_SESSION
        .try_with(|(session, _)| session.clone())
        .ok()
        .flatten()
}

/// The path and query of the GET request being handled; `None` outside a
/// request or for any other method.
pub(crate) fn request_target() -> Option<String> {
    REQUEST_SESSION
        .try_with(|(_, target)| target.clone())
        .ok()
        .flatten()
}

/// [`take_into`] for the session of the request being handled; nothing
/// outside a request.
pub(crate) async fn take_for_request(
    context: &mut tera::Context,
    locale: Option<&LocaleService>,
    lang: &str,
) {
    if let Some(session) = request_session() {
        take_into(&session, context, locale, lang).await;
    } else if !context.contains_key("messages") {
        context.insert("messages", &Vec::<serde_json::Value>::new());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_message_serializes_with_its_type_beside_the_source() {
        let m = Message {
            level: Level::Error,
            message: UiMessage::new("Could not save {name}.").arg("name", "x"),
        };
        let value = serde_json::to_value(&m).unwrap();
        assert_eq!(value["type"], "error");
        assert_eq!(value["s"], "Could not save {name}.");
        assert_eq!(serde_json::from_value::<Message>(value).unwrap(), m);
    }

    #[test]
    fn the_template_entry_carries_text_and_escaped_html() {
        let m = Message {
            level: Level::Status,
            message: UiMessage::new("Saved {title}.")
                .arg("title", "<b>")
                .link("/admin/x", "Edit"),
        };
        let value = for_template(&m, None, "en");
        assert_eq!(value["type"], "status");
        assert_eq!(value["text"], "Saved <b>.");
        assert_eq!(
            value["html"],
            "Saved &lt;b&gt;. <a href=\"&#x2F;admin&#x2F;x\">Edit</a>"
        );
    }

    #[test]
    fn a_plugin_level_name_maps_to_a_level() {
        assert_eq!(Level::from_name("error"), Level::Error);
        assert_eq!(Level::from_name(" Warning "), Level::Warning);
        assert_eq!(Level::from_name("status"), Level::Status);
        assert_eq!(Level::from_name("anything"), Level::Status);
    }
}
