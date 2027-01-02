//! Where a site's privacy notice is, and the links to it (B479p3a).
//!
//! Each site is its own controller, so each has its own notice or none
//! ([`PRIVACY_NOTICE_KEY`], read with everything else a page shows by
//! [`crate::models::SiteConfig::all_shown_here`]). `templates/base.html`
//! links it in every page's footer, and the forms that collect personal data
//! carry [`form_line`]. A notice is read, not agreed to: nothing here asks
//! for a tick.
//!
//! [`problem`] refuses an address at the form that sets it, and [`href`]
//! links only one of the same shape, since a config import stores a value no
//! form has checked.

use std::collections::HashMap;

use serde_json::Value;
use uuid::Uuid;

use crate::form::{Form, FormElement};
use crate::i18n::UiMessage;
use crate::models::site_config::PRIVACY_NOTICE_KEY;
use crate::routes::front::is_local_path;
use crate::state::AppState;

/// The context key of the notice's address, as [`href`] writes it: absent
/// with no notice.
pub const CONTEXT_KEY: &str = "privacy_notice_href";

/// The most characters a label may have.
const VERSION_MAX_CHARS: usize = 64;

/// Whether `address` is an `https` address of a host, with nothing in it a
/// browser would read another way: no sign in name, no backslash, no space,
/// quote, angle bracket or control character.
fn is_https_address(address: &str) -> bool {
    address
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        && !address
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>'))
        && url::Url::parse(address).is_ok_and(|url| {
            url.has_host() && url.username().is_empty() && url.password().is_none()
        })
}

/// What is wrong with `notice` (trimmed, not empty) as the privacy notice of
/// `site`, a hosted site, or of the network or a single site (`None`).
///
/// A path has to resolve on the site itself, by the rule of the front page
/// ([`crate::services::site_settings::front_page_problem`]).
pub async fn problem(state: &AppState, site: Option<Uuid>, notice: &str) -> Option<UiMessage> {
    if is_https_address(notice) {
        return None;
    }
    if !is_local_path(notice) {
        return Some(UiMessage::new(
            "Privacy notice must be a path on this site, beginning with \"/\" (for example /privacy), or an address beginning with https://, with no user name in it.",
        ));
    }
    let status = crate::services::site_settings::missing_here(state, site, notice).await?;
    Some(
        UiMessage::new("Privacy notice {path} does not resolve: this site answers {status} there.")
            .arg("path", notice)
            .arg("status", status.to_string()),
    )
}

/// What is wrong with the label `version` (trimmed), if anything.
pub fn version_problem(version: &str) -> Option<&'static str> {
    if crate::services::email::has_control(version) {
        Some("The label may not contain line breaks or other control characters.")
    } else {
        (version.chars().count() > VERSION_MAX_CHARS)
            .then_some("The label must be at most 64 characters.")
    }
}

/// Where a page in `language` links the notice of `shown`, what the page's
/// site shows: a path in the page's language, an `https` address as it is,
/// `None` for no notice and for a stored value no form would have accepted.
pub fn href(state: &AppState, shown: &HashMap<String, Value>, language: &str) -> Option<String> {
    let notice = shown.get(PRIVACY_NOTICE_KEY)?.as_str()?.trim();
    if is_https_address(notice) {
        return Some(notice.to_string());
    }
    if !is_local_path(notice) {
        return None;
    }
    let languages = state.languages();
    if languages.prefix(language).is_empty() {
        return Some(notice.to_string());
    }
    let in_language =
        crate::menu::navigation::path_in_language(notice, language, &languages.known());
    Some(in_language.unwrap_or_else(|| notice.to_string()))
}

/// The line a form that collects personal data shows, from the `context` of
/// its page once the site's values are in it: `None` with no notice.
pub fn form_line(context: &tera::Context) -> Option<FormElement> {
    let href = context.get(CONTEXT_KEY)?.as_str()?;
    Some(FormElement::markup(format!(
        r#"<p class="form-privacy"><a href="{}">{}</a></p>"#,
        tera::escape_html(href),
        crate::i18n::html("How this site uses your data: privacy notice", &[])
    )))
}

/// `form` with `line` in it at `weight`, just above its first button.
pub fn with_line(form: Form, line: Option<FormElement>, weight: i32) -> Form {
    match line {
        Some(line) => form.element(PRIVACY_NOTICE_KEY, line.weight(weight)),
        None => form,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_https_address_is_one() {
        for good in [
            "https://example.com",
            "https://example.com/privacy?lang=en&v=2#rights",
            "HTTPS://example.com:8443/it/informativa-qualità",
            "https://example.com/@owner",
        ] {
            assert!(is_https_address(good), "{good}");
        }
        for bad in [
            "",
            "https:",
            "https://",
            "https:example.com",
            "https:\\\\example.com",
            "http://example.com",
            "javascript:alert(1)//https://example.com",
            "https://me@example.com",
            "https://me:secret@example.com",
            "https://example.com\\@evil.example",
            "https://example.com/a b",
            "https://example.com/\"onclick=",
            "https://example.com/<script>",
            "java\nscript:alert(1)",
            "https://exam\nple.com",
        ] {
            assert!(!is_https_address(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_label_is_short_and_on_one_line() {
        assert_eq!(version_problem(""), None);
        assert_eq!(version_problem(&"é".repeat(64)), None);
        assert!(version_problem(&"x".repeat(65)).is_some());
        assert!(version_problem("May\n2027").is_some());
    }
}
