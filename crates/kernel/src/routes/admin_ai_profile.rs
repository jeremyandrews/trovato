//! The AI profile on the two AI admin pages (B407b).
//!
//! `/admin/system/ai-chat` edits the site wide guidance (brand voice, reply
//! language, boundaries) and the chatbot's persona and answer shape;
//! `/admin/system/ai-assistant` edits the Assistant's persona and answer shape
//! and one override group per registered scope. Both pages share what is here:
//! the field names, reading a post into an [`AiProfile`], the form elements,
//! the checks, and the read only panel that shows the exact system message a
//! surface would send (`services::ai_profile` renders it; nothing here
//! assembles a prompt on its own).
//!
//! A save replaces only the sections its page owns, and only when the post
//! carries any of them, so a client that posts the older, smaller form does not
//! erase the profile.

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::services::ai_profile::{
    AiProfile, BOUNDARY_TEXT_MAX_CHARS, BRAND_VOICE_MAX_CHARS, Formality, Format, LanguagePolicy,
    Length, PERSONA_TONE_MAX_CHARS, SURFACE_ASSISTANT, SURFACE_CHATBOT, SurfaceLayers,
};
use crate::state::AppState;

use super::admin_nav::AdminText;
use super::helpers::html_escape;

/// The context block the chatbot panel shows where a visitor's search
/// results would be.
pub(super) const SAMPLE_CHAT_CONTEXT: &str =
    "Sample page: Opening hours\nWe are open every day from 9 to 5.\n";

/// The snapshot the Assistant panels show where the plugin's description of
/// the thing being configured would be.
const SAMPLE_SNAPSHOT: &str =
    "Sample item: its name, colour and size, as the plugin would describe them.";

/// The conversation an Assistant panel assembles its message for.
pub(super) fn sample_conversation(
    plugin: &str,
    scope: &str,
) -> crate::models::assistant::Conversation {
    crate::models::assistant::Conversation {
        id: uuid::Uuid::nil(),
        user_id: uuid::Uuid::nil(),
        plugin: plugin.to_string(),
        scope: scope.to_string(),
        scope_id: None,
        title: "Sample".to_string(),
        status: crate::models::assistant::STATUS_OPEN.to_string(),
        snapshot: SAMPLE_SNAPSHOT.to_string(),
        links: serde_json::json!([]),
        transcript: serde_json::json!([]),
        message_count: 0,
        tokens_used: 0,
        created: 0,
        changed: 0,
    }
}

// =============================================================================
// Field names
// =============================================================================

/// The brand voice textarea.
pub(super) const BRAND_VOICE: &str = "brand_voice";
/// The reply language rule.
pub(super) const LANGUAGE_POLICY: &str = "language_policy";
/// The language a fixed rule names.
pub(super) const LANGUAGE_FIXED: &str = "language_fixed";
/// The subjects to decline.
pub(super) const DECLINE: &str = "boundary_decline";
/// What to say when the AI cannot help.
pub(super) const HANDOFF: &str = "boundary_handoff";
/// Where a person can help.
pub(super) const HANDOFF_URL: &str = "boundary_handoff_url";
/// The Preview button.
pub(super) const PREVIEW: &str = "preview";

/// The site wide fields, for "does this post carry the section".
const SITE_FIELDS: [&str; 6] = [
    BRAND_VOICE,
    LANGUAGE_POLICY,
    LANGUAGE_FIXED,
    DECLINE,
    HANDOFF,
    HANDOFF_URL,
];

/// The names of one surface's fields.
pub(super) struct SurfaceNames {
    pub persona_name: String,
    pub persona_tone: String,
    pub formality: String,
    pub length: String,
    pub format: String,
    pub cite_sources: String,
    pub use_brand: String,
}

impl SurfaceNames {
    /// A page's own surface: `chatbot_persona_name`, `assistant_length`.
    pub(super) fn flat(prefix: &str) -> Self {
        Self {
            persona_name: format!("{prefix}_persona_name"),
            persona_tone: format!("{prefix}_persona_tone"),
            formality: format!("{prefix}_formality"),
            length: format!("{prefix}_length"),
            format: format!("{prefix}_format"),
            cite_sources: format!("{prefix}_cite_sources"),
            use_brand: format!("{prefix}_use_brand"),
        }
    }

    /// One Assistant scope's group: `scope_persona_name[widget]`.
    pub(super) fn scoped(scope: &str) -> Self {
        let name = |field: &str| format!("scope_{field}[{scope}]");
        Self {
            persona_name: name("persona_name"),
            persona_tone: name("persona_tone"),
            formality: name("formality"),
            length: name("length"),
            format: name("format"),
            cite_sources: name("cite_sources"),
            use_brand: name("use_brand"),
        }
    }

    fn all(&self) -> [&str; 7] {
        [
            &self.persona_name,
            &self.persona_tone,
            &self.formality,
            &self.length,
            &self.format,
            &self.cite_sources,
            &self.use_brand,
        ]
    }
}

// =============================================================================
// Reading a post
// =============================================================================

/// Whether the post carries any of the site wide fields.
pub(super) fn posts_site_section(posted: &PostedForm) -> bool {
    SITE_FIELDS.iter().any(|name| posted.contains(name))
}

/// Whether the post carries any field of `names`.
pub(super) fn posts_surface(posted: &PostedForm, names: &SurfaceNames) -> bool {
    names.all().iter().any(|name| posted.contains(name))
}

fn text(posted: &PostedForm, name: &str) -> String {
    // A browser posts a line break as CRLF; the count the editor sees, and the
    // stored text, use LF.
    posted
        .get(name)
        .unwrap_or_default()
        .replace("\r\n", "\n")
        .trim()
        .to_string()
}

fn tri_state(posted: &PostedForm, name: &str) -> Option<bool> {
    match posted.get(name).unwrap_or_default() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// The site wide section of `profile`, replaced by what was posted.
pub(super) fn read_site(posted: &PostedForm, profile: &mut AiProfile) {
    profile.brand.voice = text(posted, BRAND_VOICE);
    let fixed = text(posted, LANGUAGE_FIXED);
    profile.language = match posted.get(LANGUAGE_POLICY).unwrap_or_default() {
        "follow_visitor" => LanguagePolicy::FollowVisitor,
        "site_default" => LanguagePolicy::SiteDefault,
        "fixed" => LanguagePolicy::Fixed(fixed),
        _ => LanguagePolicy::Unset,
    };
    profile.boundaries.decline = text(posted, DECLINE);
    profile.boundaries.handoff = text(posted, HANDOFF);
    let url = text(posted, HANDOFF_URL);
    profile.boundaries.handoff_url = (!url.is_empty()).then_some(url);
}

/// One surface's layers, as posted.
pub(super) fn read_surface(posted: &PostedForm, names: &SurfaceNames) -> SurfaceLayers {
    let mut layers = SurfaceLayers::default();
    layers.persona.name = text(posted, &names.persona_name);
    layers.persona.tone = text(posted, &names.persona_tone);
    layers.persona.formality = match posted.get(&names.formality).unwrap_or_default() {
        "plain" => Some(Formality::Plain),
        "friendly" => Some(Formality::Friendly),
        "formal" => Some(Formality::Formal),
        _ => None,
    };
    layers.answer.length = match posted.get(&names.length).unwrap_or_default() {
        "short" => Some(Length::Short),
        "medium" => Some(Length::Medium),
        "long" => Some(Length::Long),
        _ => None,
    };
    layers.answer.format = match posted.get(&names.format).unwrap_or_default() {
        "plain" => Some(Format::Plain),
        "markdown" => Some(Format::Markdown),
        _ => None,
    };
    layers.answer.cite_sources = tri_state(posted, &names.cite_sources);
    layers.use_brand = tri_state(posted, &names.use_brand);
    layers
}

/// Store `layers` under `key`, or drop the key when nothing is set: an
/// empty group is the same as none.
pub(super) fn put_surface(profile: &mut AiProfile, key: String, layers: SurfaceLayers) {
    if layers == SurfaceLayers::default() {
        profile.surfaces.remove(&key);
    } else {
        profile.surfaces.insert(key, layers);
    }
}

/// The chatbot's section of `profile`, replaced by what was posted when the
/// post carries it.
pub(super) fn read_chat_profile(posted: &PostedForm, profile: &mut AiProfile) {
    if posts_site_section(posted) {
        read_site(posted, profile);
    }
    let names = SurfaceNames::flat(SURFACE_CHATBOT);
    if posts_surface(posted, &names) {
        put_surface(
            profile,
            SURFACE_CHATBOT.to_string(),
            read_surface(posted, &names),
        );
    }
}

/// The Assistant's section of `profile` and that of each of `scopes`,
/// replaced by what was posted when the post carries it.
pub(super) fn read_assistant_profile(
    posted: &PostedForm,
    profile: &mut AiProfile,
    scopes: &[String],
) {
    let names = SurfaceNames::flat(SURFACE_ASSISTANT);
    if posts_surface(posted, &names) {
        put_surface(
            profile,
            SURFACE_ASSISTANT.to_string(),
            read_surface(posted, &names),
        );
    }
    for scope in scopes {
        let names = SurfaceNames::scoped(scope);
        if posts_surface(posted, &names) {
            put_surface(
                profile,
                format!("{SURFACE_ASSISTANT}:{scope}"),
                read_surface(posted, &names),
            );
        }
    }
}

// =============================================================================
// Checks
// =============================================================================

/// The text `n` characters long, written with a thousands separator.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The problems with `profile`: each text over its cap, on the field it was
/// typed in, and, when `site` (the page that edits the site guidance), a handoff
/// link that is not a link and a fixed language the site does not offer.
pub(super) fn check(
    site: bool,
    state: &AppState,
    text: &AdminText,
    profile: &AiProfile,
    scopes: &[String],
) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let mut over = |field: &str, label: &str, value: &str, cap: usize| {
        if value.chars().count() > cap {
            errors.push(ValidationError::field(
                field,
                text.plain(
                    "{label} is longer than {max} characters. Shorten it and save again.",
                    &[("label", label), ("max", &thousands(cap))],
                ),
            ));
        }
    };
    over(
        BRAND_VOICE,
        "The brand voice",
        &profile.brand.voice,
        BRAND_VOICE_MAX_CHARS,
    );
    over(
        DECLINE,
        "The subjects to decline",
        &profile.boundaries.decline,
        BOUNDARY_TEXT_MAX_CHARS,
    );
    over(
        HANDOFF,
        "The hand off text",
        &profile.boundaries.handoff,
        BOUNDARY_TEXT_MAX_CHARS,
    );
    let tone = |key: &str| {
        profile
            .surfaces
            .get(key)
            .map(|layers| layers.persona.tone.as_str())
            .unwrap_or_default()
            .to_string()
    };
    over(
        &SurfaceNames::flat(SURFACE_CHATBOT).persona_tone,
        "The chatbot's tone",
        &tone(SURFACE_CHATBOT),
        PERSONA_TONE_MAX_CHARS,
    );
    over(
        &SurfaceNames::flat(SURFACE_ASSISTANT).persona_tone,
        "The Assistant's tone",
        &tone(SURFACE_ASSISTANT),
        PERSONA_TONE_MAX_CHARS,
    );
    for scope in scopes {
        over(
            &SurfaceNames::scoped(scope).persona_tone,
            "This scope's tone",
            &tone(&format!("{SURFACE_ASSISTANT}:{scope}")),
            PERSONA_TONE_MAX_CHARS,
        );
    }
    if site
        && let Some(url) = profile.boundaries.handoff_url.as_deref()
        && !(url.starts_with("https://")
            || url.starts_with("http://")
            || url.starts_with('/')
            || url.starts_with("mailto:"))
    {
        errors.push(ValidationError::field(
            HANDOFF_URL,
            text.plain(
                "Enter a link that starts with https://, http://, mailto: or a slash.",
                &[],
            ),
        ));
    }
    if site && let LanguagePolicy::Fixed(code) = &profile.language {
        let known = state.known_languages();
        if !known.iter().any(|k| k.eq_ignore_ascii_case(code)) {
            errors.push(ValidationError::field(
                LANGUAGE_FIXED,
                text.plain("Choose one of the site's languages.", &[]),
            ));
        }
    }
    errors
}

// =============================================================================
// Form elements
// =============================================================================

fn options(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(value, label)| ((*value).to_string(), (*label).to_string()))
        .collect()
}

fn formality_options() -> Vec<(String, String)> {
    options(&[
        ("plain", "Plain"),
        ("friendly", "Friendly"),
        ("formal", "Formal"),
    ])
}

fn length_options() -> Vec<(String, String)> {
    options(&[("short", "Short"), ("medium", "Medium"), ("long", "Long")])
}

fn format_options() -> Vec<(String, String)> {
    options(&[("plain", "Plain text"), ("markdown", "Markdown")])
}

fn yes_no_options() -> Vec<(String, String)> {
    options(&[("yes", "Yes"), ("no", "No")])
}

fn formality_value(value: Option<Formality>) -> &'static str {
    match value {
        Some(Formality::Plain) => "plain",
        Some(Formality::Friendly) => "friendly",
        Some(Formality::Formal) => "formal",
        None => "",
    }
}

fn length_value(value: Option<Length>) -> &'static str {
    match value {
        Some(Length::Short) => "short",
        Some(Length::Medium) => "medium",
        Some(Length::Long) => "long",
        None => "",
    }
}

fn format_value(value: Option<Format>) -> &'static str {
    match value {
        Some(Format::Plain) => "plain",
        Some(Format::Markdown) => "markdown",
        None => "",
    }
}

fn tri_value(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "",
    }
}

/// A live character count for the field `id`, under it: the words are the
/// page's language, and `static/js/ai-profile-admin.js` keeps the number
/// current as the person types (the count is right without it).
fn counter(text: &AdminText, id: &str, value: &str, max: usize) -> String {
    let template = text.html(
        "{count} of {max} characters",
        &[("count", "{count}"), ("max", &thousands(max))],
    );
    let now = text.html(
        "{count} of {max} characters",
        &[
            ("count", &thousands(value.chars().count())),
            ("max", &thousands(max)),
        ],
    );
    format!(
        r#"<p class="form-item__description ai-count" id="{id}-count" data-count-for="{id}" data-count-max="{max}" data-count-template="{template}">{now}</p>"#
    )
}

/// The site wide fieldset: brand voice, reply language, boundaries.
pub(super) fn site_fieldset(
    state: &AppState,
    text: &AdminText,
    profile: &AiProfile,
) -> FormElement {
    let (policy, fixed) = match &profile.language {
        LanguagePolicy::Unset => ("", String::new()),
        LanguagePolicy::FollowVisitor => ("follow_visitor", String::new()),
        LanguagePolicy::SiteDefault => ("site_default", String::new()),
        LanguagePolicy::Fixed(code) => ("fixed", code.clone()),
    };
    let languages: Vec<(String, String)> = state
        .known_languages()
        .iter()
        .map(|code| {
            (
                code.clone(),
                format!(
                    "{} ({code})",
                    crate::services::ai_profile::language_name(code)
                ),
            )
        })
        .collect();
    FormElement::fieldset()
        .title("Site guidance")
        .description(
            "Optional. Added below the core prompt and never above it, so nothing here can \
             override its rules. The Assistant uses the brand voice only where its own setting \
             says so.",
        )
        .child(
            BRAND_VOICE,
            FormElement::textarea(6)
                .title("Brand voice")
                .description(
                    "How the site sounds, in your own words: warm or dry, short words or long, \
                     what to avoid.",
                )
                .default_value(profile.brand.voice.clone())
                .attribute("aria-describedby", format!("{BRAND_VOICE}-count"))
                .suffix(counter(
                    text,
                    BRAND_VOICE,
                    &profile.brand.voice,
                    BRAND_VOICE_MAX_CHARS,
                ))
                .weight(0),
        )
        .child(
            LANGUAGE_POLICY,
            FormElement::select(options(&[
                ("follow_visitor", "Follow the visitor"),
                ("site_default", "The site's default language"),
                ("fixed", "Always one language"),
            ]))
            .title("Reply language")
            .description(
                "Not set leaves the choice to the model. Following the visitor answers in the \
                 language of the page, the chatbot's visitor, or the Assistant's person.",
            )
            .placeholder("Not set")
            .default_value(policy)
            .weight(1),
        )
        .child(
            LANGUAGE_FIXED,
            FormElement::select(languages)
                .data_options()
                .title("Language to always use")
                .description("Used only when the reply language is Always one language.")
                .placeholder("Choose a language")
                .default_value(fixed)
                .weight(2),
        )
        .child(
            DECLINE,
            FormElement::textarea(3)
                .title("Subjects to decline")
                .description("What the AI should refuse to discuss, for example legal advice.")
                .default_value(profile.boundaries.decline.clone())
                .attribute("aria-describedby", format!("{DECLINE}-count"))
                .suffix(counter(
                    text,
                    DECLINE,
                    &profile.boundaries.decline,
                    BOUNDARY_TEXT_MAX_CHARS,
                ))
                .weight(3),
        )
        .child(
            HANDOFF,
            FormElement::textarea(3)
                .title("When it cannot help")
                .description("What the AI says when it cannot help, and who can.")
                .default_value(profile.boundaries.handoff.clone())
                .attribute("aria-describedby", format!("{HANDOFF}-count"))
                .suffix(counter(
                    text,
                    HANDOFF,
                    &profile.boundaries.handoff,
                    BOUNDARY_TEXT_MAX_CHARS,
                ))
                .weight(4),
        )
        .child(
            HANDOFF_URL,
            FormElement::input("text")
                .attribute("inputmode", "url")
                .title("Where a person can help")
                .description("A contact page or a form. Leave blank for none.")
                .default_value(profile.boundaries.handoff_url.clone().unwrap_or_default())
                .weight(5),
        )
        .weight(1)
}

/// A select of one surface field, empty meaning "not set".
fn pick(
    title: &str,
    options: Vec<(String, String)>,
    value: &str,
    hint: &str,
    weight: i32,
) -> FormElement {
    FormElement::select(options)
        .title(title)
        .description(hint)
        .placeholder("Not set")
        .default_value(value)
        .weight(weight)
}

/// A page's own surface as a fieldset: persona, tone, formality, answer
/// shape and whether the brand voice applies.
pub(super) fn surface_fieldset(
    text: &AdminText,
    title: &str,
    description: &str,
    names: &SurfaceNames,
    layers: &SurfaceLayers,
    brand_default: &str,
) -> FormElement {
    FormElement::fieldset()
        .title(title)
        .description(description)
        .child(
            &names.persona_name,
            FormElement::textfield()
                .title("Name")
                .description("What it calls itself. Leave blank for no name.")
                .default_value(layers.persona.name.clone())
                .weight(0),
        )
        .child(
            &names.persona_tone,
            FormElement::textarea(2)
                .title("Tone")
                .description("A few words on how it speaks, for example cheerful and patient.")
                .default_value(layers.persona.tone.clone())
                .attribute("aria-describedby", format!("{}-count", names.persona_tone))
                .suffix(counter(
                    text,
                    &names.persona_tone,
                    &layers.persona.tone,
                    PERSONA_TONE_MAX_CHARS,
                ))
                .weight(1),
        )
        .child(
            &names.formality,
            pick(
                "Formality",
                formality_options(),
                formality_value(layers.persona.formality),
                "How formal its words are.",
                2,
            ),
        )
        .child(
            &names.length,
            pick(
                "Answer length",
                length_options(),
                length_value(layers.answer.length),
                "Not set leaves the length to the model.",
                3,
            ),
        )
        .child(
            &names.format,
            pick(
                "Answer format",
                format_options(),
                format_value(layers.answer.format),
                "Whether answers may use Markdown.",
                4,
            ),
        )
        .child(
            &names.cite_sources,
            pick(
                "Link the pages used",
                yes_no_options(),
                tri_value(layers.answer.cite_sources),
                "Whether answers link the pages they drew on.",
                5,
            ),
        )
        .child(
            &names.use_brand,
            pick(
                "Use the brand voice",
                yes_no_options(),
                tri_value(layers.use_brand),
                brand_default,
                6,
            ),
        )
}

// =============================================================================
// Scope override groups
// =============================================================================

/// What a scope's group inherits for one field, in words: the Assistant's
/// own value, or that nothing is set.
fn inherited(value: Option<String>) -> String {
    value.unwrap_or_else(|| "not set".to_string())
}

/// The override group of one scope for `admin/ai-assistant-scopes.html`:
/// every field optional, each with the value it inherits.
pub(super) fn scope_group(profile: &AiProfile, scope: &str) -> serde_json::Value {
    let names = SurfaceNames::scoped(scope);
    let own = profile
        .surfaces
        .get(&format!("{SURFACE_ASSISTANT}:{scope}"))
        .cloned()
        .unwrap_or_default();
    let base = profile
        .surfaces
        .get(SURFACE_ASSISTANT)
        .cloned()
        .unwrap_or_default();
    let present = |value: &str| (!value.trim().is_empty()).then(|| value.trim().to_string());
    let label = |pairs: Vec<(String, String)>, value: &str| {
        pairs
            .into_iter()
            .find(|(v, _)| v == value)
            .map(|(_, label)| label)
    };
    let select = |name: &str,
                  id: &str,
                  title: &str,
                  pairs: Vec<(String, String)>,
                  value: &str,
                  inherits: Option<String>| {
        serde_json::json!({
            "kind": "select",
            "name": name,
            "id": id,
            "label": title,
            "value": value,
            "inherits": inherited(inherits),
            "options": pairs
                .into_iter()
                .map(|(v, l)| serde_json::json!({"value": v, "label": l}))
                .collect::<Vec<_>>(),
        })
    };
    let field =
        |name: &str, id: &str, title: &str, value: &str, inherits: Option<String>, rows: u32| {
            // An inherited name or tone is the editor's own text, not a phrase to translate.
            let literal = inherits.is_some();
            serde_json::json!({
                "kind": "text",
                "literal": literal,
                "name": name,
                "id": id,
                "label": title,
                "value": value,
                "rows": rows,
                "inherits": inherited(inherits),
            })
        };
    let slug = |part: &str| format!("scope-{part}-{scope}");
    let brand_inherits = match base.use_brand {
        Some(true) => "yes",
        Some(false) => "no",
        None => "no, the Assistant's default",
    };
    serde_json::json!([
        field(
            &names.persona_name,
            &slug("persona-name"),
            "Name",
            &own.persona.name,
            present(&base.persona.name),
            1
        ),
        field(
            &names.persona_tone,
            &slug("persona-tone"),
            "Tone",
            &own.persona.tone,
            present(&base.persona.tone),
            2
        ),
        select(
            &names.formality,
            &slug("formality"),
            "Formality",
            formality_options(),
            formality_value(own.persona.formality),
            label(formality_options(), formality_value(base.persona.formality))
        ),
        select(
            &names.length,
            &slug("length"),
            "Answer length",
            length_options(),
            length_value(own.answer.length),
            label(length_options(), length_value(base.answer.length))
        ),
        select(
            &names.format,
            &slug("format"),
            "Answer format",
            format_options(),
            format_value(own.answer.format),
            label(format_options(), format_value(base.answer.format))
        ),
        select(
            &names.cite_sources,
            &slug("cite-sources"),
            "Link the pages used",
            yes_no_options(),
            tri_value(own.answer.cite_sources),
            label(yes_no_options(), tri_value(base.answer.cite_sources))
        ),
        select(
            &names.use_brand,
            &slug("use-brand"),
            "Use the brand voice",
            yes_no_options(),
            tri_value(own.use_brand),
            Some(brand_inherits.to_string())
        ),
    ])
}

// =============================================================================
// The effective prompt panel
// =============================================================================

/// An estimate of the tokens in `message`: a token is about four characters.
fn estimate_tokens(message: &str) -> usize {
    message.chars().count().div_ceil(4)
}

/// One read only panel, collapsed unless `open`, showing `message`: the exact
/// system message `key`'s surface would send for the sample context, its
/// length in characters and an estimate in tokens.
pub(super) fn prompt_panel(
    text: &AdminText,
    key: &str,
    title: &str,
    message: &str,
    open: bool,
) -> String {
    let chars = message.chars().count();
    let id: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let note = text.html(
        "{chars} characters, about {tokens} tokens. The sample context stands in for what a real \
         request adds, and a reply language that follows the visitor is shown in the site's \
         default language.",
        &[
            ("chars", &thousands(chars)),
            ("tokens", &thousands(estimate_tokens(message))),
        ],
    );
    format!(
        r#"<details class="ai-prompt" data-effective-prompt="{key}"{open}><summary>{title}</summary><p class="form-item__description" id="prompt-note-{id}">{note}</p><pre class="ai-prompt__text" id="prompt-text-{id}" tabindex="0" aria-describedby="prompt-note-{id}">{message}</pre></details>"#,
        key = html_escape(key),
        open = if open { " open" } else { "" },
        title = text.html(title, &[]),
        message = crate::i18n::data_html(message),
    )
}
