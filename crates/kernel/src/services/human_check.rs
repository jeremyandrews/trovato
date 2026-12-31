//! The `form.human_check` slot (B317a, `docs/design/slots.md`).
//!
//! A form the kernel marks (its id is in [`DEFAULT_FORMS`], or in
//! `HUMAN_CHECK_FORMS` when the operator set it) asks an anonymous visitor to
//! pass a human check. The provider is the one plugin the operator chose with
//! `SLOT_FORM_HUMAN_CHECK`; the built in provider describes nothing and passes
//! everything, so with it no form changes.
//!
//! The provider answers two questions through one tap. `describe` returns
//! data: a script URL, a `div` with `class` and `data-*` attributes, the name
//! of the posted field its script fills, and the sources the page's policy
//! must allow. The kernel validates every part ([`validate`]) and renders the
//! widget itself, so no markup of the plugin's reaches the page. `verify`
//! hears the posted token, the visitor's address and the form id once per
//! submission and answers `pass`, `fail` or `error`.
//!
//! The failure rule is [`HumanCheck::verify`]: anything but `pass` refuses the
//! submission. A refused or missing description, a trap, a timeout and an
//! unreadable answer all refuse it too, with "try again". The slot is `one`,
//! so nothing falls over.
//!
//! The description is cached per site for [`CACHE_TTL`]. Saving one of the
//! provider plugin's own variables on this server drops the cache at once
//! ([`forget`], called where `site_config` is written); another server sees
//! the change when its copy expires.
//!
//! The token field the provider names is read from the raw submission, so it
//! must not be the name of anything the form itself holds: a field named
//! `password` would hand the provider the visitor's password. The names a
//! marked form holds are kept with its state ([`TAKEN_NAMES`]), and a token
//! field among them refuses the submission without asking the provider.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use trovato_sdk::types::{
    HUMAN_CHECK_REQUEST_VERSION, HumanCheckCsp, HumanCheckDescription, HumanCheckRequest,
    HumanCheckResult, HumanCheckVerdict,
};
use uuid::Uuid;

use crate::slots::{FORM_HUMAN_CHECK, Provider, SlotChoices};
use crate::tap::{DispatchOutcome, RequestState, TapDispatcher, UserContext};

/// The forms that ask an anonymous visitor for the check unless
/// `HUMAN_CHECK_FORMS` names others: commenting, registering, asking for a
/// password reset and the contact form. Sign in is left out: its lockout
/// already limits guessing, and a check there would stand in the way of every
/// person signing in.
pub const DEFAULT_FORMS: &[&str] = &[
    "comment_form",
    "user_register",
    "user_password_reset_request",
    "trovato_contact_message",
];

/// The name of the widget's element on a form, and of the field its errors
/// are shown beside.
pub const ELEMENT: &str = "human_check";

/// Shown when the provider could not be asked or could not answer.
pub const TRY_AGAIN: &str = "The human check could not be completed. Please try again.";

/// Shown when the submission carries no token.
pub const MISSING: &str = "Complete the human check before sending the form.";

/// Shown for a `fail` that carries no message of its own.
pub const FAILED: &str = "The human check did not pass. Please try again.";

/// How long a description is kept.
pub const CACHE_TTL: Duration = Duration::from_secs(60);

/// The most characters of a provider's `fail` message shown.
const MESSAGE_MAX_CHARS: usize = 200;

/// The most bytes of a token sent to the provider; a longer one is no token.
const TOKEN_MAX_BYTES: usize = 4096;

/// The most attributes the element may carry.
const MAX_ATTRIBUTES: usize = 16;

/// The most bytes of one attribute value.
const MAX_ATTRIBUTE_BYTES: usize = 512;

/// The most sources one directive may gain.
const MAX_SOURCES: usize = 8;

/// The most bytes of the script URL.
const MAX_SCRIPT_BYTES: usize = 2048;

/// The key of a marked form's state (`FormState::extra`) holding the base
/// name of every element the form had before the widget was added. A token
/// field among them is refused; a state without the key (a form whose widget
/// could not be shown) refuses every submission.
pub const TAKEN_NAMES: &str = "human_check_taken_names";

/// Bumped by [`forget`]: a cached description of an older generation is
/// asked again.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The plugins chosen as the provider in this process, whose variables
/// [`forget`] watches.
static PROVIDERS: RwLock<Option<HashSet<String>>> = RwLock::new(None);

/// Drop every cached description in this process: a provider plugin's
/// variable was saved, and its description may read it. `key` is the
/// `site_config` key written; only a provider's own variables
/// (`plugin.<provider>.*`) count, so another plugin's writes ask nothing again.
pub fn forget(key: &str) {
    let Some(plugin) = key
        .strip_prefix("plugin.")
        .and_then(|rest| rest.split_once('.'))
        .map(|(plugin, _)| plugin)
    else {
        return;
    };
    let watched = PROVIDERS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|p| p.contains(plugin));
    if watched {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the token field `field` is, by base name (the part before any
/// `[`), one of the names in `taken`.
pub fn collides(field: &str, taken: &[&str]) -> bool {
    let base = field.split('[').next().unwrap_or(field);
    taken
        .iter()
        .any(|t| t.split('[').next().unwrap_or(t) == base)
}

/// Read `HUMAN_CHECK_FORMS`: unset or blank is [`DEFAULT_FORMS`]; otherwise a
/// comma separated list of form ids, which replaces it.
///
/// # Errors
///
/// An entry that is not a form id (lowercase letters, digits and
/// underscores), or a value of separators only, which would otherwise leave
/// every form unguarded.
pub fn forms_from_setting(raw: Option<&str>) -> Result<Vec<String>, String> {
    let Some(raw) = raw.filter(|r| !r.trim().is_empty()) else {
        return Ok(DEFAULT_FORMS.iter().map(|f| (*f).to_string()).collect());
    };
    let mut forms = Vec::new();
    for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let valid = entry
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return Err(format!(
                "'{entry}' is not a form id (lowercase letters, digits and underscores)"
            ));
        }
        if !forms.iter().any(|f| f == entry) {
            forms.push(entry.to_string());
        }
    }
    if forms.is_empty() {
        return Err("names no form id; leave it unset for the default forms".to_string());
    }
    Ok(forms)
}

/// A description the kernel accepted: what the form renders and reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widget {
    /// The provider's script, an `https` URL.
    pub script: String,
    /// The element's attributes, `class` and `data-*` only, in name order.
    pub attributes: Vec<(String, String)>,
    /// The posted field the script fills with the token.
    pub token_field: String,
    /// The sources the page's policy allows.
    pub csp: HumanCheckCsp,
}

/// Whether `source` is a bare `https://host[:port]` origin: no path, no
/// wildcard, no user, nothing a policy could read as more than one origin.
pub fn is_bare_https_origin(source: &str) -> bool {
    let Some(rest) = source.strip_prefix("https://") else {
        return false;
    };
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()));
    // The parser must read the same origin back: no path, no trailing dot of
    // a different meaning, no default port written out.
    host_ok
        && port_ok
        && url::Url::parse(source)
            .ok()
            .is_some_and(|u| u.origin().ascii_serialization() == source.to_ascii_lowercase())
}

/// Check a provider's description.
///
/// # Errors
///
/// Why it was refused: a script that is not one `https` URL, an element other
/// than a `div`, an attribute other than `class` or `data-*`, a token field
/// outside `[A-Za-z0-9_-]` (or starting with `_`, the kernel's own fields), or
/// a policy source that is not a bare `https` origin.
pub fn validate(description: HumanCheckDescription) -> Result<Widget, String> {
    let HumanCheckDescription {
        script,
        element,
        token_field,
        csp,
    } = description;

    let parsed = url::Url::parse(&script).map_err(|_| "the script is not a URL".to_string())?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || script.len() > MAX_SCRIPT_BYTES
        || script.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("the script is not one https URL".to_string());
    }

    if element.tag != "div" {
        return Err(format!("the element is a '{}', not a div", element.tag));
    }
    if element.attributes.len() > MAX_ATTRIBUTES {
        return Err("the element has too many attributes".to_string());
    }
    let mut attributes = Vec::with_capacity(element.attributes.len());
    for (name, value) in element.attributes {
        let data_name = name.strip_prefix("data-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        });
        if name != "class" && !data_name {
            return Err(format!("the element may not carry the attribute '{name}'"));
        }
        if value.len() > MAX_ATTRIBUTE_BYTES || value.chars().any(char::is_control) {
            return Err(format!(
                "the value of '{name}' is too long or holds a control character"
            ));
        }
        attributes.push((name, value));
    }

    let field_ok = !token_field.is_empty()
        && token_field.len() <= 64
        && !token_field.starts_with('_')
        && token_field
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !field_ok {
        return Err("the token field is not a name of [A-Za-z0-9_-]".to_string());
    }

    for (directive, sources) in [
        ("script_src", &csp.script_src),
        ("frame_src", &csp.frame_src),
        ("connect_src", &csp.connect_src),
    ] {
        if sources.len() > MAX_SOURCES {
            return Err(format!("{directive} names too many sources"));
        }
        if let Some(bad) = sources.iter().find(|s| !is_bare_https_origin(s)) {
            return Err(format!(
                "{directive} source '{bad}' is not a bare https origin"
            ));
        }
    }

    Ok(Widget {
        script,
        attributes,
        token_field,
        csp,
    })
}

/// A provider's `fail` message as it may be shown: no control characters, at
/// most [`MESSAGE_MAX_CHARS`] characters, [`FAILED`] when nothing is left.
/// The templates escape it.
fn shown_message(message: Option<&str>) -> String {
    let cleaned: String = message
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE_MAX_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        FAILED.to_string()
    } else {
        cleaned.to_string()
    }
}

/// One site's cached description, shared with every request that reads it.
struct Cached {
    at: Instant,
    generation: u64,
    widget: Result<Arc<Widget>, String>,
}

/// The slot as the forms pipeline uses it: which forms are marked, the
/// provider, and its description cached.
pub struct HumanCheck {
    /// The plugin chosen, or `None` for the built in provider.
    provider: Option<String>,
    /// The marked form ids.
    forms: Vec<String>,
    /// Descriptions by site.
    cache: Mutex<HashMap<Uuid, Cached>>,
}

impl Default for HumanCheck {
    /// The built in provider: no form is marked and nothing is asked.
    fn default() -> Self {
        Self {
            provider: None,
            forms: Vec::new(),
            cache: Mutex::new(HashMap::new()),
        }
    }
}

impl HumanCheck {
    /// The slot for the operator's choice and the marked `forms`.
    pub fn new(choices: &SlotChoices, forms: Vec<String>) -> Self {
        let provider = match choices.providers(FORM_HUMAN_CHECK).first() {
            Some(Provider::Plugin(name)) => Some(name.clone()),
            Some(Provider::Builtin) | None => None,
        };
        if let Some(name) = &provider {
            PROVIDERS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(HashSet::new)
                .insert(name.clone());
        }
        Self {
            provider,
            forms,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The plugin chosen, or `None` for the built in provider.
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// Whether a submission of `form_id` by `viewer` must pass the check: a
    /// plugin fills the slot, the form is marked, and the viewer is anonymous.
    pub fn applies(&self, form_id: &str, viewer: &UserContext) -> bool {
        viewer.is_anonymous() && self.marks(form_id)
    }

    /// Whether a plugin fills the slot and `form_id` is marked, whoever the
    /// viewer: the cheap test a caller makes before finding out who that is.
    pub fn marks(&self, form_id: &str) -> bool {
        self.provider.is_some() && self.forms.iter().any(|f| f == form_id)
    }

    /// The provider's description, validated, from the cache when it is
    /// fresh. `state` carries the services the provider's variables are read
    /// through.
    ///
    /// # Errors
    ///
    /// Why there is no usable description, for the log: the built in provider,
    /// a refused description, a trap, a timeout or an unreadable answer.
    pub async fn describe(
        &self,
        dispatcher: &TapDispatcher,
        state: &RequestState,
    ) -> Result<Arc<Widget>, String> {
        let site =
            crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID);
        let generation = GENERATION.load(Ordering::Relaxed);
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&site)
            .filter(|c| c.generation == generation && c.at.elapsed() < CACHE_TTL)
        {
            return cached.widget.clone();
        }
        let widget = self.ask_describe(dispatcher, state).await.map(Arc::new);
        if let Err(why) = &widget {
            tracing::error!(
                plugin = ?self.provider,
                reason = %why,
                "the human check provider's description was refused: marked forms refuse every anonymous submission"
            );
        }
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Sites come and go: an entry no request could use any more is dropped.
        cache.retain(|_, c| c.generation == generation && c.at.elapsed() < CACHE_TTL);
        cache.insert(
            site,
            Cached {
                at: Instant::now(),
                generation,
                widget: widget.clone(),
            },
        );
        widget
    }

    /// Ask the provider to describe its widget, and check the answer.
    async fn ask_describe(
        &self,
        dispatcher: &TapDispatcher,
        state: &RequestState,
    ) -> Result<Widget, String> {
        let request = HumanCheckRequest::Describe {
            v: HUMAN_CHECK_REQUEST_VERSION,
        };
        let output = self.call(dispatcher, state, &request).await?;
        let description: HumanCheckDescription =
            serde_json::from_str(&output).map_err(|e| format!("unreadable description: {e}"))?;
        validate(description)
    }

    /// Dispatch `request` to the provider, and its output.
    async fn call(
        &self,
        dispatcher: &TapDispatcher,
        state: &RequestState,
        request: &HumanCheckRequest,
    ) -> Result<String, String> {
        let Some(plugin) = self.provider.as_deref() else {
            return Err("the built in provider describes nothing".to_string());
        };
        let tap = crate::slots::slot(FORM_HUMAN_CHECK)
            .map(|s| s.tap)
            .ok_or_else(|| "the slot is not registered".to_string())?;
        let input = serde_json::to_string(request).map_err(|e| e.to_string())?;
        match dispatcher
            .dispatch_to_plugin_outcome(tap, &input, plugin, state.clone())
            .await
        {
            DispatchOutcome::Ok(result) => Ok(result.output),
            DispatchOutcome::NoHandler => Err("does not implement the tap".to_string()),
            DispatchOutcome::CpuExhausted => Err("ran out of its CPU budget".to_string()),
            DispatchOutcome::WallClockExceeded => Err("ran past its time limit".to_string()),
            DispatchOutcome::Failed(e) => Err(format!("failed: {e}")),
        }
    }

    /// Verify one submission of `form_id`: read the token from the field the
    /// description names with `read` (the raw submission, not the rendered
    /// inputs, since the provider's script adds the field in the browser) and
    /// ask the provider once. `taken` is every name the form itself holds; a
    /// token field among them is refused without being read, so a provider
    /// is never handed a password or any other input of the form.
    ///
    /// This is the slot's failure rule. Only `pass` lets the submission go
    /// on; anything else refuses it.
    ///
    /// # Errors
    ///
    /// The words to show beside the widget: [`MISSING`] for no token, the
    /// provider's own (shortened) for `fail`, [`TRY_AGAIN`] for anything
    /// else (no usable description, `error`, a trap, a timeout, an
    /// unreadable answer).
    pub async fn verify(
        &self,
        dispatcher: &TapDispatcher,
        state: &RequestState,
        form_id: &str,
        taken: &[&str],
        read: impl Fn(&str) -> Option<String>,
        client_address: &str,
    ) -> Result<(), String> {
        let widget = self
            .describe(dispatcher, state)
            .await
            .map_err(|_| TRY_AGAIN.to_string())?;
        if collides(&widget.token_field, taken) {
            tracing::error!(
                plugin = ?self.provider,
                form_id,
                token_field = %widget.token_field,
                "the human check provider's token field names one of the form's own inputs: refused"
            );
            return Err(TRY_AGAIN.to_string());
        }
        let token = read(&widget.token_field).unwrap_or_default();
        let token = token.trim();
        if token.is_empty() || token.len() > TOKEN_MAX_BYTES {
            return Err(MISSING.to_string());
        }
        let request = HumanCheckRequest::Verify {
            v: HUMAN_CHECK_REQUEST_VERSION,
            token: token.to_string(),
            client_address: client_address.to_string(),
            form_id: form_id.to_string(),
        };
        let output = match self.call(dispatcher, state, &request).await {
            Ok(output) => output,
            Err(why) => {
                tracing::warn!(plugin = ?self.provider, form_id, reason = %why, "human check provider failed");
                return Err(TRY_AGAIN.to_string());
            }
        };
        match serde_json::from_str::<HumanCheckVerdict>(&output) {
            Ok(HumanCheckVerdict {
                result: HumanCheckResult::Pass,
                ..
            }) => Ok(()),
            Ok(HumanCheckVerdict {
                result: HumanCheckResult::Fail,
                message,
            }) => Err(shown_message(message.as_deref())),
            Ok(HumanCheckVerdict {
                result: HumanCheckResult::Error,
                message,
            }) => {
                tracing::warn!(
                    plugin = ?self.provider,
                    form_id,
                    message = message.as_deref().unwrap_or_default(),
                    "human check provider answered error"
                );
                Err(TRY_AGAIN.to_string())
            }
            Err(e) => {
                tracing::warn!(plugin = ?self.provider, form_id, error = %e, "unreadable human check answer");
                Err(TRY_AGAIN.to_string())
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use trovato_sdk::types::HumanCheckElement;

    fn good() -> HumanCheckDescription {
        HumanCheckDescription {
            script: "https://challenges.example.com/api.js?render=explicit".to_string(),
            element: HumanCheckElement {
                tag: "div".to_string(),
                attributes: [
                    ("class".to_string(), "challenge".to_string()),
                    ("data-sitekey".to_string(), "abc".to_string()),
                ]
                .into(),
            },
            token_field: "cf-turnstile-response".to_string(),
            csp: HumanCheckCsp {
                script_src: vec!["https://challenges.example.com".to_string()],
                frame_src: vec!["https://challenges.example.com".to_string()],
                connect_src: vec!["https://api.example.com:8443".to_string()],
            },
        }
    }

    #[test]
    fn a_good_description_is_accepted() {
        let w = validate(good()).unwrap();
        assert_eq!(w.token_field, "cf-turnstile-response");
        assert_eq!(w.attributes.len(), 2);
    }

    #[test]
    fn a_script_that_is_not_one_https_url_is_refused() {
        for script in [
            "http://challenges.example.com/api.js",
            "//challenges.example.com/api.js",
            "javascript:alert(1)",
            "data:text/javascript,alert(1)",
            "https://user@challenges.example.com/api.js",
            "https://challenges.example.com/a.js https://evil.test/b.js",
        ] {
            let mut d = good();
            d.script = script.to_string();
            assert!(validate(d).is_err(), "{script}");
        }
    }

    #[test]
    fn only_a_div_with_class_and_data_attributes_is_accepted() {
        let mut d = good();
        d.element.tag = "iframe".to_string();
        assert!(validate(d).is_err());
        for name in [
            "onload", "style", "id", "src", "data-", "data-X", "data-a b",
        ] {
            let mut d = good();
            d.element
                .attributes
                .insert(name.to_string(), "x".to_string());
            assert!(validate(d).is_err(), "{name}");
        }
        let mut d = good();
        d.element
            .attributes
            .insert("data-theme".to_string(), "a\nb".to_string());
        assert!(validate(d).is_err(), "a control character");
    }

    #[test]
    fn a_token_field_outside_the_charset_is_refused() {
        for field in [
            "",
            "token field",
            "token\"",
            "_token",
            "a.b",
            &"x".repeat(65),
        ] {
            let mut d = good();
            d.token_field = field.to_string();
            assert!(validate(d).is_err(), "{field}");
        }
    }

    #[test]
    fn only_bare_https_origins_are_sources() {
        for good_source in [
            "https://challenges.example.com",
            "https://a-b.example.com:8443",
        ] {
            assert!(is_bare_https_origin(good_source), "{good_source}");
        }
        for bad in [
            "https:",
            "https://",
            "http://example.com",
            "https://*.example.com",
            "*",
            "'unsafe-inline'",
            "'self'",
            "https://example.com/",
            "https://example.com/path",
            "https://example.com:443",
            "https://example.com;script-src *",
            "https://example.com https://evil.test",
            "https://user@example.com",
            "https://example.com:",
            "https://.example.com",
        ] {
            assert!(!is_bare_https_origin(bad), "{bad}");
            let mut d = good();
            d.csp.frame_src = vec![bad.to_string()];
            assert!(validate(d).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_form_list_defaults_and_is_replaced_by_the_setting() {
        assert_eq!(forms_from_setting(None).unwrap(), DEFAULT_FORMS);
        assert_eq!(forms_from_setting(Some("  ")).unwrap(), DEFAULT_FORMS);
        assert_eq!(
            forms_from_setting(Some("user_login, user_register,user_login")).unwrap(),
            ["user_login", "user_register"]
        );
        assert!(forms_from_setting(Some("user login")).is_err());
        for separators in [",", " , ,", ",,,"] {
            assert!(
                forms_from_setting(Some(separators)).is_err(),
                "{separators:?} would guard no form"
            );
        }
        assert!(
            !DEFAULT_FORMS.contains(&"user_login"),
            "sign in is left out"
        );
    }

    #[test]
    fn only_an_anonymous_viewer_of_a_marked_form_with_a_plugin_is_checked() {
        let plugin = SlotChoices::from_settings(|k| {
            (k == "SLOT_FORM_HUMAN_CHECK").then(|| "plugin:p".into())
        })
        .unwrap();
        let forms = forms_from_setting(None).unwrap();
        let check = HumanCheck::new(&plugin, forms.clone());
        let anonymous = UserContext::anonymous();
        let member = UserContext::authenticated(Uuid::now_v7(), vec![]);
        assert!(check.applies("user_register", &anonymous));
        assert!(!check.applies("user_register", &member));
        assert!(!check.applies("user_login", &anonymous));
        let builtin = HumanCheck::new(&SlotChoices::default(), forms);
        assert!(!builtin.applies("user_register", &anonymous));
        assert!(!HumanCheck::default().applies("user_register", &anonymous));
    }

    #[test]
    fn a_fail_message_is_cleaned_and_shortened() {
        assert_eq!(shown_message(None), FAILED);
        assert_eq!(shown_message(Some(" \u{7} ")), FAILED);
        assert_eq!(shown_message(Some("a\nb")), "ab");
        assert_eq!(shown_message(Some(&"x".repeat(500))).chars().count(), 200);
    }

    #[test]
    fn saving_the_providers_variable_starts_a_new_generation() {
        let choices = SlotChoices::from_settings(|k| {
            (k == "SLOT_FORM_HUMAN_CHECK").then(|| "plugin:hc_generation_probe".into())
        })
        .unwrap();
        let _check = HumanCheck::new(&choices, forms_from_setting(None).unwrap());
        let before = GENERATION.load(Ordering::Relaxed);
        forget("plugin.hc_generation_probe.site_key");
        assert!(GENERATION.load(Ordering::Relaxed) > before);
    }

    #[test]
    fn another_plugins_variable_is_not_watched() {
        let choices = SlotChoices::from_settings(|k| {
            (k == "SLOT_FORM_HUMAN_CHECK").then(|| "plugin:hc_watched_probe".into())
        })
        .unwrap();
        let _check = HumanCheck::new(&choices, forms_from_setting(None).unwrap());
        let watched = |plugin: &str| {
            PROVIDERS
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|p| p.contains(plugin))
        };
        assert!(watched("hc_watched_probe"));
        assert!(!watched("hc_never_a_provider"));
    }

    #[test]
    fn a_token_field_naming_a_form_input_collides() {
        let taken = ["name", "mail", "password", "confirm_password", "_token"];
        assert!(collides("password", &taken));
        assert!(collides("password[0]", &taken));
        assert!(collides("confirm_password", &taken));
        assert!(!collides("cf-turnstile-response", &taken));
        assert!(collides("mail", &["mail[0]"]));
    }
}
