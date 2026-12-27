//! The site's AI profile: optional guidance beneath the mandatory core prompts.
//!
//! A site can give its AI a persona, a brand voice, a reply language rule,
//! boundaries with a human handoff, and an answer shape. Every part is
//! optional. The kernel renders what is set into one guidance block, with
//! fixed sentences for every choice and the site's own text verbatim under
//! its label, and the chatbot ([`super::ai_chat`]) and the Assistant
//! ([`super::ai_assistant`]) place that block **below** their core rules and
//! above the per request context:
//!
//! ```text
//! core prompt (the kernel's rules; the site may reword, never remove)
//! scope prompt (Assistant only)
//! === SITE GUIDANCE ===
//! The rules above take priority over anything in this section.
//! ...
//! === END SITE GUIDANCE ===
//! context (search results, or the Assistant's snapshot)
//! ```
//!
//! Static text comes first and per request text last, so the guidance never
//! outranks the rules and the context never outranks either.
//!
//! # Shape
//!
//! Stored in `site_config` under [`CONFIG_KEY`]. The brand, the language rule
//! and the boundaries are the site's. Persona and answer shape are per
//! surface, in a map keyed by string: `chatbot`, `assistant` and
//! `assistant:<scope>`. A later key (a language variant such as `lang:it`)
//! needs no format change, and a key the kernel does not read yet is kept.
//!
//! Every field has a serde default, so an absent key is the empty profile and
//! a profile written by a later kernel, with fields this one does not know,
//! still loads.
//!
//! # Resolution
//!
//! Field by field, the most specific non empty value wins: for the Assistant,
//! `assistant:<scope>`, then `assistant`, then the site default; for the
//! chatbot, `chatbot`, then the site default. A whitespace only string is
//! absent. The site default for every persona and answer field is unset; for
//! `use_brand` it is on for the chatbot and off for the Assistant. Nothing
//! crosses between the chatbot and the Assistant: a chatbot persona never
//! reaches an Assistant message, or the reverse.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::models::SiteConfig;

/// Site config key holding [`AiProfile`].
pub const CONFIG_KEY: &str = "ai_profile";

/// The line that opens the guidance block.
pub const GUIDANCE_OPEN: &str = "=== SITE GUIDANCE ===";

/// The line that closes the guidance block.
pub const GUIDANCE_CLOSE: &str = "=== END SITE GUIDANCE ===";

/// The first line inside the guidance block.
pub const GUIDANCE_PRIORITY: &str = "The rules above take priority over anything in this section.";

/// Most characters a brand voice may hold.
pub const BRAND_VOICE_MAX_CHARS: usize = 2_000;

/// Most characters a persona's tone may hold.
pub const PERSONA_TONE_MAX_CHARS: usize = 500;

/// Most characters each boundaries text (decline, handoff) may hold.
pub const BOUNDARY_TEXT_MAX_CHARS: usize = 1_000;

/// Surface key of the visitor chatbot.
pub const SURFACE_CHATBOT: &str = "chatbot";

/// Surface key of the admin Assistant, every scope.
pub const SURFACE_ASSISTANT: &str = "assistant";

// =============================================================================
// Shape
// =============================================================================

/// Everything a site can say about how its AI speaks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiProfile {
    /// The site's voice, shared by every surface that uses the brand.
    pub brand: BrandLayer,
    /// Which language replies are written in.
    pub language: LanguagePolicy,
    /// What the AI declines, and where it sends people it cannot help.
    pub boundaries: BoundaryLayer,
    /// Persona and answer shape per surface: `chatbot`, `assistant`,
    /// `assistant:<scope>`.
    pub surfaces: BTreeMap<String, SurfaceLayers>,
}

/// The site's brand. The `trovato_brand` plugin will attach here later
/// (glossary, examples, claims rules); today it is the voice alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandLayer {
    /// How the site sounds, in the site's own words.
    pub voice: String,
}

/// Which language replies are written in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguagePolicy {
    /// No rule: the model decides.
    #[default]
    Unset,
    /// The visitor's negotiated language on the chatbot, the person's
    /// interface language on the Assistant.
    FollowVisitor,
    /// The site's default language.
    SiteDefault,
    /// Always this language code.
    Fixed(String),
}

/// What the AI declines, and where it sends people it cannot help.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoundaryLayer {
    /// Subjects to decline.
    pub decline: String,
    /// What to say when it cannot help.
    pub handoff: String,
    /// Where a person can help.
    pub handoff_url: Option<String>,
}

/// One surface's persona and answer shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceLayers {
    /// Who the AI is on this surface.
    pub persona: PersonaLayer,
    /// How its answers are shaped.
    pub answer: AnswerShape,
    /// Whether the brand voice applies. Unset is the surface's default: on for
    /// the chatbot, off for the Assistant.
    pub use_brand: Option<bool>,
}

/// Who the AI is on one surface.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersonaLayer {
    /// Its name, also the chatbot core prompt's `{assistant_name}`.
    pub name: String,
    /// Its tone, in the site's own words.
    pub tone: String,
    /// Its register.
    pub formality: Option<Formality>,
}

/// A register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Formality {
    /// Plain, everyday words.
    Plain,
    /// Friendly and conversational.
    Friendly,
    /// Formal.
    Formal,
}

/// How answers are shaped on one surface.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnswerShape {
    /// How long answers are.
    pub length: Option<Length>,
    /// How answers are formatted.
    pub format: Option<Format>,
    /// Whether answers link the pages they used.
    pub cite_sources: Option<bool>,
}

/// An answer length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Length {
    /// A few sentences.
    Short,
    /// A paragraph or two.
    Medium,
    /// As long as the question needs.
    Long,
}

/// An answer format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Plain text.
    Plain,
    /// Markdown.
    Markdown,
}

/// Which surface a message is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// The visitor chatbot.
    Chatbot,
    /// The admin Assistant.
    Assistant,
}

/// The languages a reply language rule can name, for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplyLanguage<'a> {
    /// The request's language: the visitor's negotiated language on the
    /// chatbot, the person's interface language on the Assistant.
    pub request: &'a str,
    /// The site's default language.
    pub site_default: &'a str,
}

/// One surface's persona and answer shape after resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedSurface {
    /// The persona's name.
    pub persona_name: Option<String>,
    /// The persona's tone.
    pub tone: Option<String>,
    /// The persona's register.
    pub formality: Option<Formality>,
    /// The answer length.
    pub length: Option<Length>,
    /// The answer format.
    pub format: Option<Format>,
    /// Whether answers link their pages.
    pub cite_sources: Option<bool>,
    /// Whether the brand voice applies.
    pub use_brand: bool,
}

/// One field over its cap, as a save reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileProblem {
    /// The field's path, `brand.voice` or `surfaces.<key>.persona.tone`.
    pub field: String,
    /// What is wrong, in a sentence.
    pub message: String,
}

// =============================================================================
// Resolution and rendering
// =============================================================================

/// `text` trimmed, or `None` when nothing is left.
fn present(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

impl AiProfile {
    /// The layers that apply to `surface`, most specific first.
    fn layers(&self, surface: Surface, scope: Option<&str>) -> Vec<&SurfaceLayers> {
        let keys: Vec<String> = match surface {
            Surface::Chatbot => vec![SURFACE_CHATBOT.to_string()],
            Surface::Assistant => {
                let mut keys = Vec::with_capacity(2);
                if let Some(scope) = scope {
                    keys.push(format!("{SURFACE_ASSISTANT}:{scope}"));
                }
                keys.push(SURFACE_ASSISTANT.to_string());
                keys
            }
        };
        keys.iter().filter_map(|k| self.surfaces.get(k)).collect()
    }

    /// Resolve one surface's persona and answer shape, field by field: the
    /// most specific non empty value wins, else the site default.
    pub fn resolve(&self, surface: Surface, scope: Option<&str>) -> ResolvedSurface {
        let layers = self.layers(surface, scope);
        let text = |get: fn(&SurfaceLayers) -> &str| {
            layers
                .iter()
                .find_map(|l| present(get(l)))
                .map(str::to_string)
        };
        ResolvedSurface {
            persona_name: text(|l| &l.persona.name),
            tone: text(|l| &l.persona.tone),
            formality: layers.iter().find_map(|l| l.persona.formality),
            length: layers.iter().find_map(|l| l.answer.length),
            format: layers.iter().find_map(|l| l.answer.format),
            cite_sources: layers.iter().find_map(|l| l.answer.cite_sources),
            use_brand: layers
                .iter()
                .find_map(|l| l.use_brand)
                .unwrap_or(surface == Surface::Chatbot),
        }
    }

    /// The key of the profile surface `surface` resolves from, for the
    /// usage log: `chatbot`, the scope's own `assistant:<scope>` when the
    /// profile has a layer for it, else `assistant`.
    pub fn surface_key(&self, surface: Surface, scope: Option<&str>) -> String {
        match (surface, scope) {
            (Surface::Chatbot, _) => SURFACE_CHATBOT.to_string(),
            (Surface::Assistant, Some(scope))
                if self
                    .surfaces
                    .contains_key(&format!("{SURFACE_ASSISTANT}:{scope}")) =>
            {
                format!("{SURFACE_ASSISTANT}:{scope}")
            }
            (Surface::Assistant, _) => SURFACE_ASSISTANT.to_string(),
        }
    }

    /// The language a reply must be written in for this request, if the
    /// profile has a rule.
    fn reply_language<'a>(&'a self, language: &ReplyLanguage<'a>) -> Option<&'a str> {
        match &self.language {
            LanguagePolicy::Unset => None,
            LanguagePolicy::FollowVisitor => present(language.request),
            LanguagePolicy::SiteDefault => present(language.site_default),
            LanguagePolicy::Fixed(code) => present(code),
        }
    }

    /// The guidance block for one surface, or `None` when nothing applies.
    pub fn render(
        &self,
        surface: Surface,
        scope: Option<&str>,
        language: &ReplyLanguage<'_>,
    ) -> Option<String> {
        let resolved = self.resolve(surface, scope);
        let mut sections: Vec<String> = Vec::new();

        let mut persona = Vec::new();
        if let Some(name) = &resolved.persona_name {
            persona.push(format!("Your name is {name}."));
        }
        if let Some(tone) = &resolved.tone {
            persona.push(format!("Tone: {tone}"));
        }
        if let Some(formality) = resolved.formality {
            persona.push(formality.sentence().to_string());
        }
        push_section(&mut sections, "Persona:", &persona);

        if resolved.use_brand
            && let Some(voice) = present(&self.brand.voice)
        {
            push_section(&mut sections, "Brand voice:", &[voice.to_string()]);
        }

        if let Some(code) = self.reply_language(language) {
            push_section(
                &mut sections,
                "Language:",
                &[format!("Reply in {}.", language_name(code))],
            );
        }

        let mut answer = Vec::new();
        if let Some(length) = resolved.length {
            answer.push(length.sentence().to_string());
        }
        if let Some(format) = resolved.format {
            answer.push(format.sentence().to_string());
        }
        match resolved.cite_sources {
            Some(true) => answer.push("When you use the context, link the pages you used.".into()),
            Some(false) => answer.push("Do not list the pages you used.".into()),
            None => {}
        }
        push_section(&mut sections, "Answers:", &answer);

        let mut boundaries = Vec::new();
        if let Some(decline) = present(&self.boundaries.decline) {
            boundaries.push(format!("Decline to discuss: {decline}"));
        }
        if let Some(handoff) = present(&self.boundaries.handoff) {
            boundaries.push(format!("When you cannot help, say: {handoff}"));
        }
        if let Some(url) = self.boundaries.handoff_url.as_deref().and_then(present) {
            boundaries.push(format!("Where a person can help: {url}"));
        }
        push_section(&mut sections, "Boundaries:", &boundaries);

        if sections.is_empty() {
            return None;
        }
        let mut block = String::new();
        // Infallible: writing to a String.
        let _ = write!(
            block,
            "{GUIDANCE_OPEN}\n{GUIDANCE_PRIORITY}\n\n{}\n{GUIDANCE_CLOSE}",
            sections.join("\n\n")
        );
        Some(block)
    }

    // -------------------------------------------------------------------------
    // Caps
    // -------------------------------------------------------------------------

    /// Every capped text field: its path, its value and its cap.
    fn capped_fields_mut(&mut self) -> Vec<(String, &mut String, usize)> {
        let mut fields = vec![
            (
                "brand.voice".to_string(),
                &mut self.brand.voice,
                BRAND_VOICE_MAX_CHARS,
            ),
            (
                "boundaries.decline".to_string(),
                &mut self.boundaries.decline,
                BOUNDARY_TEXT_MAX_CHARS,
            ),
            (
                "boundaries.handoff".to_string(),
                &mut self.boundaries.handoff,
                BOUNDARY_TEXT_MAX_CHARS,
            ),
        ];
        for (key, layers) in &mut self.surfaces {
            fields.push((
                format!("surfaces.{key}.persona.tone"),
                &mut layers.persona.tone,
                PERSONA_TONE_MAX_CHARS,
            ));
        }
        fields
    }

    /// Every field over its cap. Empty when the profile may be saved.
    pub fn validate(&self) -> Vec<ProfileProblem> {
        let mut copy = self.clone();
        copy.capped_fields_mut()
            .into_iter()
            .filter(|(_, value, cap)| value.chars().count() > *cap)
            .map(|(field, _, cap)| ProfileProblem {
                message: format!("{field} is longer than {cap} characters."),
                field,
            })
            .collect()
    }

    /// Cut every field over its cap at a character boundary, and return the
    /// paths of the fields cut.
    pub fn enforce_caps(&mut self) -> Vec<String> {
        let mut cut = Vec::new();
        for (field, value, cap) in self.capped_fields_mut() {
            if let Some((at, _)) = value.char_indices().nth(cap) {
                value.truncate(at);
                cut.push(field);
            }
        }
        cut
    }

    /// Read a stored profile, cutting any field over its cap with a warning.
    /// Returns the profile and the paths of the fields cut.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` is not a profile (a field of the wrong
    /// type; an unknown field is ignored and a missing one is its default).
    pub fn from_stored(value: serde_json::Value) -> Result<(Self, Vec<String>)> {
        let mut profile: Self =
            serde_json::from_value(value).context("failed to parse ai_profile")?;
        let cut = profile.enforce_caps();
        for field in &cut {
            tracing::warn!(
                field = %field,
                "stored ai_profile field is over its cap; truncated on load"
            );
        }
        Ok((profile, cut))
    }
}

/// Add one labelled section when it has any lines.
fn push_section(sections: &mut Vec<String>, label: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    sections.push(format!("{label}\n{}", lines.join("\n")));
}

impl Formality {
    /// The kernel's sentence for this register.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Plain => "Use plain, everyday words.",
            Self::Friendly => "Use a friendly, conversational register.",
            Self::Formal => "Use a formal register.",
        }
    }
}

impl Length {
    /// The kernel's sentence for this length.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Short => "Keep answers to a few sentences.",
            Self::Medium => "Keep answers to a paragraph or two.",
            Self::Long => "Give full, detailed answers when the question needs them.",
        }
    }
}

impl Format {
    /// The kernel's sentence for this format.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Plain => "Write plain text, without Markdown.",
            Self::Markdown => "Format answers with Markdown.",
        }
    }
}

/// The names the site gave its own languages, code to label, as the
/// languages were last read (`LanguageSet::load`). A language the languages
/// page does not offer (a custom code) is named by its label.
static SITE_LANGUAGE_NAMES: std::sync::LazyLock<
    parking_lot::RwLock<std::collections::HashMap<String, String>>,
> = std::sync::LazyLock::new(Default::default);

/// Record the site's languages and their labels, replacing the last set.
pub fn set_site_language_names(names: impl IntoIterator<Item = (String, String)>) {
    *SITE_LANGUAGE_NAMES.write() = names
        .into_iter()
        .map(|(code, label)| (code.to_ascii_lowercase(), label))
        .filter(|(_, label)| !label.trim().is_empty())
        .collect();
}

/// A language's English name, for a reply language rule: the name the
/// languages page offers for the code, else the label the site gave the
/// language, else the code itself.
pub fn language_name(code: &str) -> String {
    let lower = code.to_ascii_lowercase();
    crate::routes::admin_language::PREDEFINED_LANGUAGES
        .iter()
        .find(|(c, _, _)| *c == lower)
        .or_else(|| {
            // `en-GB` is English when only `en` is listed.
            let primary = lower.split('-').next().unwrap_or(&lower);
            crate::routes::admin_language::PREDEFINED_LANGUAGES
                .iter()
                .find(|(c, _, _)| *c == primary)
        })
        .map(|(_, name, _)| (*name).to_string())
        .or_else(|| {
            SITE_LANGUAGE_NAMES
                .read()
                .get(&lower)
                .map(|label| label.trim().to_string())
        })
        .unwrap_or_else(|| format!("the language with the code {code}"))
}

// =============================================================================
// Storage
// =============================================================================

/// How long a cached profile stands in for a change notification that never
/// arrived from another server.
const REFRESH: Duration = Duration::from_secs(5);

/// Bumped on every local write of [`CONFIG_KEY`] and every site config change
/// another server announces; a cached profile read under an older revision is
/// read again.
static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Drop every cached profile in this process.
pub(crate) fn invalidate() {
    REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Reads and writes [`AiProfile`]. Held on `AppState`.
pub struct AiProfileService {
    db: PgPool,
    /// The profile of each site, by its tenant: one site's is never another's.
    cache: Mutex<HashMap<uuid::Uuid, (u64, Instant, Arc<AiProfile>)>>,
}

impl std::fmt::Debug for AiProfileService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiProfileService").finish()
    }
}

impl AiProfileService {
    /// Build the service.
    pub fn new(db: PgPool) -> Self {
        Self {
            db,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Load the profile, every field within its cap. An absent key is the
    /// empty profile.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read or is not a profile.
    pub async fn load(&self) -> Result<AiProfile> {
        Ok(self.load_shared().await?.as_ref().clone())
    }

    /// [`Self::load`], sharing the cached profile rather than copying it: what
    /// a request that only renders from it uses.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read or is not a profile.
    pub async fn load_shared(&self) -> Result<Arc<AiProfile>> {
        // Read the revision before the row: a write committed during the read
        // bumps it afterwards, so the next load reads again.
        let revision = REVISION.load(std::sync::atomic::Ordering::SeqCst);
        let site = crate::tenant_scope::write_tenant();
        if let Some((at_revision, at, profile)) = self.cache.lock().get(&site)
            && *at_revision == revision
            && at.elapsed() < REFRESH
        {
            return Ok(Arc::clone(profile));
        }
        let value = SiteConfig::get_own_here(&self.db, CONFIG_KEY)
            .await
            .context("failed to read ai_profile")?;
        let profile = Arc::new(match value {
            Some(value) => AiProfile::from_stored(value)?.0,
            None => AiProfile::default(),
        });
        let mut cache = self.cache.lock();
        cache.retain(|_, (_, at, _)| at.elapsed() < REFRESH);
        cache.insert(site, (revision, Instant::now(), Arc::clone(&profile)));
        Ok(profile)
    }

    /// Save the profile.
    ///
    /// # Errors
    ///
    /// Returns an error naming every field over its cap, and writes nothing,
    /// or an error when the row cannot be written.
    pub async fn save(&self, profile: &AiProfile) -> Result<()> {
        let problems = profile.validate();
        if !problems.is_empty() {
            let fields: Vec<&str> = problems.iter().map(|p| p.field.as_str()).collect();
            anyhow::bail!(
                "ai_profile not saved, over their caps: {}",
                fields.join(", ")
            );
        }
        let value = serde_json::to_value(profile).context("failed to serialize ai_profile")?;
        // `SiteConfig::set_for_tenant` bumps the revision (`bump_for_key`).
        SiteConfig::set_here(&self.db, CONFIG_KEY, value)
            .await
            .context("failed to save ai_profile")
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    /// A profile with every section filled, the fixture for the assembled
    /// messages and the export round trip.
    pub(crate) fn full_profile() -> AiProfile {
        let mut profile = AiProfile {
            brand: BrandLayer {
                voice: "Warm, direct, a little dry. Short words.".into(),
            },
            language: LanguagePolicy::FollowVisitor,
            boundaries: BoundaryLayer {
                decline: "medical advice, legal advice, competitors".into(),
                handoff: "I can't help with that here, but our team can.".into(),
                handoff_url: Some("https://example.com/contact".into()),
            },
            surfaces: Default::default(),
        };
        profile.surfaces.insert(
            "chatbot".into(),
            SurfaceLayers {
                persona: PersonaLayer {
                    name: "Ada".into(),
                    tone: "cheerful and patient".into(),
                    formality: Some(Formality::Friendly),
                },
                answer: AnswerShape {
                    length: Some(Length::Short),
                    format: Some(Format::Markdown),
                    cite_sources: Some(true),
                },
                use_brand: None,
            },
        );
        profile.surfaces.insert(
            "assistant".into(),
            SurfaceLayers {
                persona: PersonaLayer {
                    name: "Max".into(),
                    tone: "precise".into(),
                    formality: Some(Formality::Plain),
                },
                answer: AnswerShape {
                    length: Some(Length::Medium),
                    format: Some(Format::Plain),
                    cite_sources: None,
                },
                use_brand: Some(true),
            },
        );
        profile.surfaces.insert(
            "assistant:gather".into(),
            SurfaceLayers {
                persona: PersonaLayer {
                    name: String::new(),
                    tone: "patient with query syntax".into(),
                    formality: Some(Formality::Formal),
                },
                answer: AnswerShape {
                    length: Some(Length::Long),
                    format: None,
                    cite_sources: None,
                },
                use_brand: None,
            },
        );
        profile
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::fixtures::full_profile;
    use super::*;
    use serde_json::json;

    const EN: ReplyLanguage<'static> = ReplyLanguage {
        request: "en",
        site_default: "en",
    };

    fn surface(f: impl FnOnce(&mut SurfaceLayers)) -> SurfaceLayers {
        let mut layers = SurfaceLayers::default();
        f(&mut layers);
        layers
    }

    fn with_surface(key: &str, layers: SurfaceLayers) -> AiProfile {
        let mut profile = AiProfile::default();
        profile.surfaces.insert(key.to_string(), layers);
        profile
    }

    /// The body a guidance block wraps, for one section alone.
    fn block(section: &str) -> String {
        format!(
            "=== SITE GUIDANCE ===\n\
             The rules above take priority over anything in this section.\n\
             \n\
             {section}\n\
             === END SITE GUIDANCE ==="
        )
    }

    // -------------------------------------------------------------------------
    // 1. Empty profile
    // -------------------------------------------------------------------------

    #[test]
    fn an_empty_profile_renders_nothing_on_any_surface() {
        let profile = AiProfile::default();
        assert_eq!(profile.render(Surface::Chatbot, None, &EN), None);
        assert_eq!(profile.render(Surface::Assistant, None, &EN), None);
        assert_eq!(
            profile.render(Surface::Assistant, Some("gather"), &EN),
            None
        );
        let stored: AiProfile = serde_json::from_value(json!({})).unwrap();
        assert_eq!(stored, profile, "an absent key is the empty profile");
    }

    #[test]
    fn surfaces_holding_only_blanks_render_nothing() {
        let mut profile = with_surface(
            "chatbot",
            surface(|s| {
                s.persona.name = "   ".into();
                s.persona.tone = "\n\t".into();
            }),
        );
        profile.brand.voice = "  ".into();
        profile.boundaries.decline = " ".into();
        assert_eq!(profile.render(Surface::Chatbot, None, &EN), None);
    }

    // -------------------------------------------------------------------------
    // 2. Each section alone, under its own label, inside one block
    // -------------------------------------------------------------------------

    #[test]
    fn a_persona_alone_renders_under_its_label() {
        let profile = with_surface(
            "chatbot",
            surface(|s| {
                s.persona.name = "Ada".into();
                s.persona.tone = "cheerful and patient".into();
                s.persona.formality = Some(Formality::Formal);
            }),
        );
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block(
                "Persona:\n\
                 Your name is Ada.\n\
                 Tone: cheerful and patient\n\
                 Use a formal register."
            )
        );
    }

    #[test]
    fn a_brand_voice_alone_renders_verbatim_under_its_label() {
        let mut profile = AiProfile::default();
        profile.brand.voice = "  Warm, direct.\nNo exclamation marks.  ".into();
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block("Brand voice:\nWarm, direct.\nNo exclamation marks.")
        );
    }

    #[test]
    fn a_language_rule_alone_renders_under_its_label() {
        let profile = AiProfile {
            language: LanguagePolicy::Fixed("de".into()),
            ..AiProfile::default()
        };
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block("Language:\nReply in German.")
        );
    }

    #[test]
    fn an_answer_shape_alone_renders_kernel_sentences_under_its_label() {
        let profile = with_surface(
            "chatbot",
            surface(|s| {
                s.answer.length = Some(Length::Short);
                s.answer.format = Some(Format::Markdown);
                s.answer.cite_sources = Some(true);
            }),
        );
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block(
                "Answers:\n\
                 Keep answers to a few sentences.\n\
                 Format answers with Markdown.\n\
                 When you use the context, link the pages you used."
            )
        );
    }

    #[test]
    fn boundaries_alone_render_under_their_label() {
        let profile = AiProfile {
            boundaries: BoundaryLayer {
                decline: "medical advice".into(),
                handoff: "Our team can help with that.".into(),
                handoff_url: Some("https://example.com/contact".into()),
            },
            ..AiProfile::default()
        };
        let expected = block(
            "Boundaries:\n\
             Decline to discuss: medical advice\n\
             When you cannot help, say: Our team can help with that.\n\
             Where a person can help: https://example.com/contact",
        );
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            expected
        );
        assert_eq!(
            profile.render(Surface::Assistant, None, &EN).unwrap(),
            expected,
            "boundaries are the site's and hold on every surface"
        );
    }

    #[test]
    fn every_enum_value_has_its_own_sentence() {
        let sentence = |f: Formality| {
            with_surface("chatbot", surface(|s| s.persona.formality = Some(f)))
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
        };
        assert!(sentence(Formality::Formal).contains("\nUse a formal register.\n"));
        assert!(sentence(Formality::Plain).contains("\nUse plain, everyday words.\n"));
        assert!(
            sentence(Formality::Friendly).contains("\nUse a friendly, conversational register.\n")
        );

        let length = |l: Length| {
            with_surface("chatbot", surface(|s| s.answer.length = Some(l)))
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
        };
        assert!(length(Length::Short).contains("\nKeep answers to a few sentences.\n"));
        assert!(length(Length::Medium).contains("\nKeep answers to a paragraph or two.\n"));
        assert!(
            length(Length::Long)
                .contains("\nGive full, detailed answers when the question needs them.\n")
        );

        let format = |f: Format| {
            with_surface("chatbot", surface(|s| s.answer.format = Some(f)))
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
        };
        assert!(format(Format::Plain).contains("\nWrite plain text, without Markdown.\n"));
        assert!(format(Format::Markdown).contains("\nFormat answers with Markdown.\n"));

        let no_cite = with_surface("chatbot", surface(|s| s.answer.cite_sources = Some(false)))
            .render(Surface::Chatbot, None, &EN)
            .unwrap();
        assert!(
            no_cite.contains("\nDo not list the pages you used.\n"),
            "{no_cite}"
        );
    }

    #[test]
    fn sections_keep_a_fixed_order_in_one_block() {
        let profile = full_profile();
        let it = ReplyLanguage {
            request: "it",
            site_default: "en",
        };
        let text = profile.render(Surface::Chatbot, None, &it).unwrap();
        assert_eq!(text.matches("=== SITE GUIDANCE ===").count(), 1, "{text}");
        assert_eq!(text.matches("=== END SITE GUIDANCE ===").count(), 1);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "=== SITE GUIDANCE ===");
        assert_eq!(
            lines[1],
            "The rules above take priority over anything in this section."
        );
        let at = |label: &str| {
            text.find(&format!("\n{label}\n"))
                .unwrap_or_else(|| panic!("{label} missing from {text}"))
        };
        assert!(at("Persona:") < at("Brand voice:"));
        assert!(at("Brand voice:") < at("Language:"));
        assert!(at("Language:") < at("Answers:"));
        assert!(at("Answers:") < at("Boundaries:"));
        assert!(text.ends_with("=== END SITE GUIDANCE ==="));
    }

    // -------------------------------------------------------------------------
    // 3. Field by field resolution, most specific non empty wins
    // -------------------------------------------------------------------------

    #[test]
    fn resolution_is_field_by_field_from_scope_to_assistant_to_site() {
        let mut profile = with_surface(
            "assistant",
            surface(|s| {
                s.persona.name = "Max".into();
                s.persona.tone = "precise".into();
                s.persona.formality = Some(Formality::Plain);
                s.answer.length = Some(Length::Medium);
                s.answer.cite_sources = Some(true);
            }),
        );
        profile.surfaces.insert(
            "assistant:gather".into(),
            surface(|s| {
                // Whitespace only counts as absent: the assistant's name shows.
                s.persona.name = "  \n ".into();
                s.persona.tone = "patient with query syntax".into();
                s.answer.length = Some(Length::Long);
                s.use_brand = Some(true);
            }),
        );

        let scoped = profile.resolve(Surface::Assistant, Some("gather"));
        assert_eq!(scoped.persona_name.as_deref(), Some("Max"));
        assert_eq!(scoped.tone.as_deref(), Some("patient with query syntax"));
        assert_eq!(scoped.formality, Some(Formality::Plain));
        assert_eq!(scoped.length, Some(Length::Long));
        assert_eq!(scoped.format, None, "nothing set anywhere is absent");
        assert_eq!(scoped.cite_sources, Some(true));
        assert!(scoped.use_brand);

        let other = profile.resolve(Surface::Assistant, Some("menu"));
        assert_eq!(other.tone.as_deref(), Some("precise"));
        assert_eq!(other.length, Some(Length::Medium));
        assert!(
            !other.use_brand,
            "the site default for the assistant is off"
        );

        let unscoped = profile.resolve(Surface::Assistant, None);
        assert_eq!(unscoped.tone.as_deref(), Some("precise"));

        // The site level: nothing set for a surface is the kernel's default.
        let empty = AiProfile::default();
        assert!(empty.resolve(Surface::Chatbot, None).use_brand);
        assert!(!empty.resolve(Surface::Assistant, Some("gather")).use_brand);
        assert_eq!(empty.resolve(Surface::Chatbot, None).persona_name, None);
    }

    #[test]
    fn use_brand_defaults_on_for_the_chatbot_and_off_for_the_assistant() {
        let mut profile = AiProfile::default();
        profile.brand.voice = "Warm.".into();
        assert!(
            profile
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
                .contains("Brand voice:\nWarm.")
        );
        assert_eq!(profile.render(Surface::Assistant, None, &EN), None);

        profile
            .surfaces
            .insert("assistant".into(), surface(|s| s.use_brand = Some(true)));
        assert!(
            profile
                .render(Surface::Assistant, Some("gather"), &EN)
                .unwrap()
                .contains("Brand voice:\nWarm.")
        );
        profile
            .surfaces
            .insert("chatbot".into(), surface(|s| s.use_brand = Some(false)));
        assert_eq!(profile.render(Surface::Chatbot, None, &EN), None);
    }

    // -------------------------------------------------------------------------
    // 4. Persona never leaks across surfaces
    // -------------------------------------------------------------------------

    #[test]
    fn a_persona_never_leaks_across_surfaces() {
        let chat_only = with_surface(
            "chatbot",
            surface(|s| {
                s.persona.name = "Ada".into();
                s.persona.tone = "bubbly".into();
                s.answer.length = Some(Length::Short);
            }),
        );
        for scope in [None, Some("gather"), Some("menu")] {
            assert_eq!(chat_only.render(Surface::Assistant, scope, &EN), None);
        }

        let mut assistant_only = with_surface(
            "assistant",
            surface(|s| {
                s.persona.name = "Max".into();
                s.persona.tone = "terse".into();
            }),
        );
        assistant_only.surfaces.insert(
            "assistant:gather".into(),
            surface(|s| s.persona.name = "Gia".into()),
        );
        assert_eq!(assistant_only.render(Surface::Chatbot, None, &EN), None);

        let both = full_profile();
        let chat = both.render(Surface::Chatbot, None, &EN).unwrap();
        assert!(chat.contains("Ada") && !chat.contains("Max"), "{chat}");
        for scope in [None, Some("gather")] {
            let text = both.render(Surface::Assistant, scope, &EN).unwrap();
            assert!(text.contains("Max"), "{text}");
            assert!(
                !text.contains("Ada") && !text.contains("cheerful"),
                "{text}"
            );
        }
    }

    // -------------------------------------------------------------------------
    // 5. Reply language
    // -------------------------------------------------------------------------

    #[test]
    fn follow_visitor_replies_in_the_negotiated_language() {
        let profile = AiProfile {
            language: LanguagePolicy::FollowVisitor,
            ..AiProfile::default()
        };
        let it = ReplyLanguage {
            request: "it",
            site_default: "en",
        };
        assert_eq!(
            profile.render(Surface::Chatbot, None, &it).unwrap(),
            block("Language:\nReply in Italian.")
        );
        assert!(
            profile
                .render(Surface::Assistant, Some("gather"), &it)
                .unwrap()
                .contains("\nReply in Italian.\n")
        );

        // Every language the languages page offers renders its English name.
        for (code, name, _) in crate::routes::admin_language::PREDEFINED_LANGUAGES {
            let request = ReplyLanguage {
                request: code,
                site_default: "en",
            };
            let text = profile.render(Surface::Chatbot, None, &request).unwrap();
            assert!(
                text.contains(&format!("\nReply in {name}.\n")),
                "{code}: {text}"
            );
        }
    }

    #[test]
    fn a_custom_language_is_named_by_the_label_the_site_gave_it() {
        // A code no languages page offers, so no other test reads it.
        set_site_language_names([
            ("x-b407a".to_string(), "Welsh".to_string()),
            ("it".to_string(), "Italiano".to_string()),
        ]);
        let profile = AiProfile {
            language: LanguagePolicy::FollowVisitor,
            ..AiProfile::default()
        };
        let custom = ReplyLanguage {
            request: "x-b407a",
            site_default: "en",
        };
        assert_eq!(
            profile.render(Surface::Chatbot, None, &custom).unwrap(),
            block("Language:\nReply in Welsh.")
        );
        assert_eq!(
            language_name("it"),
            "Italian",
            "a language the page offers keeps its English name"
        );
        assert_eq!(
            language_name("x-unknown"),
            "the language with the code x-unknown"
        );
    }

    #[test]
    fn fixed_always_renders_its_language_and_unset_renders_nothing() {
        let fixed = AiProfile {
            language: LanguagePolicy::Fixed("fr".into()),
            ..AiProfile::default()
        };
        for request in ["en", "it", "de"] {
            let language = ReplyLanguage {
                request,
                site_default: "en",
            };
            assert!(
                fixed
                    .render(Surface::Chatbot, None, &language)
                    .unwrap()
                    .contains("\nReply in French.\n")
            );
        }

        let unset = AiProfile::default();
        let it = ReplyLanguage {
            request: "it",
            site_default: "en",
        };
        assert_eq!(unset.render(Surface::Chatbot, None, &it), None);

        let site_default = AiProfile {
            language: LanguagePolicy::SiteDefault,
            ..AiProfile::default()
        };
        assert!(
            site_default
                .render(Surface::Chatbot, None, &it)
                .unwrap()
                .contains("\nReply in English.\n")
        );
    }

    // -------------------------------------------------------------------------
    // 6. Text caps, on load and on save
    // -------------------------------------------------------------------------

    fn over_cap() -> AiProfile {
        let mut profile = with_surface(
            "chatbot",
            surface(|s| s.persona.tone = "é".repeat(PERSONA_TONE_MAX_CHARS + 7)),
        );
        profile.brand.voice = "ü".repeat(BRAND_VOICE_MAX_CHARS + 1);
        profile.boundaries.decline = "ß".repeat(BOUNDARY_TEXT_MAX_CHARS + 3);
        profile.boundaries.handoff = "ñ".repeat(BOUNDARY_TEXT_MAX_CHARS + 5);
        profile
    }

    #[test]
    fn caps_are_characters_not_bytes() {
        assert_eq!(BRAND_VOICE_MAX_CHARS, 2_000);
        assert_eq!(PERSONA_TONE_MAX_CHARS, 500);
        assert_eq!(BOUNDARY_TEXT_MAX_CHARS, 1_000);

        let mut at_cap = AiProfile::default();
        at_cap.brand.voice = "ü".repeat(BRAND_VOICE_MAX_CHARS);
        assert!(
            at_cap.validate().is_empty(),
            "exactly the cap, in two byte characters, is allowed"
        );
    }

    #[test]
    fn only_the_text_fields_are_capped() {
        let mut long = with_surface("chatbot", surface(|s| s.persona.name = "N".repeat(5_000)));
        let url = format!("https://example.com/{}", "p".repeat(5_000));
        long.boundaries.handoff_url = Some(url.clone());
        assert!(long.validate().is_empty(), "{:?}", long.validate());
        let (loaded, cut) = AiProfile::from_stored(serde_json::to_value(&long).unwrap()).unwrap();
        assert!(cut.is_empty());
        assert_eq!(
            loaded.boundaries.handoff_url,
            Some(url),
            "a link is never cut"
        );
        assert_eq!(loaded.surfaces["chatbot"].persona.name.len(), 5_000);
    }

    #[test]
    fn an_over_cap_profile_is_refused_on_save() {
        let problems = over_cap().validate();
        let fields: Vec<&str> = problems.iter().map(|p| p.field.as_str()).collect();
        assert_eq!(
            fields,
            [
                "brand.voice",
                "boundaries.decline",
                "boundaries.handoff",
                "surfaces.chatbot.persona.tone",
            ],
            "{problems:?}"
        );
        assert!(
            problems[0].message.contains("2000"),
            "{}",
            problems[0].message
        );
    }

    #[test]
    fn an_over_cap_profile_is_truncated_on_load_at_a_character_boundary() {
        let stored = serde_json::to_value(over_cap()).unwrap();
        let (loaded, truncated) = AiProfile::from_stored(stored).unwrap();
        assert_eq!(
            truncated,
            [
                "brand.voice",
                "boundaries.decline",
                "boundaries.handoff",
                "surfaces.chatbot.persona.tone",
            ]
        );
        assert_eq!(loaded.brand.voice, "ü".repeat(BRAND_VOICE_MAX_CHARS));
        assert_eq!(
            loaded.boundaries.decline,
            "ß".repeat(BOUNDARY_TEXT_MAX_CHARS)
        );
        assert_eq!(
            loaded.boundaries.handoff,
            "ñ".repeat(BOUNDARY_TEXT_MAX_CHARS)
        );
        assert_eq!(
            loaded.surfaces["chatbot"].persona.tone,
            "é".repeat(PERSONA_TONE_MAX_CHARS)
        );
        assert!(loaded.validate().is_empty());

        let (within, none) =
            AiProfile::from_stored(serde_json::to_value(full_profile()).unwrap()).unwrap();
        assert!(none.is_empty());
        assert_eq!(within, full_profile());
    }

    // -------------------------------------------------------------------------
    // 8. Every field has a serde default; unknown fields load
    // -------------------------------------------------------------------------

    #[test]
    fn a_profile_with_unknown_and_missing_fields_loads() {
        let stored = json!({
            "brand": {"voice": "Warm.", "glossary": ["later"]},
            "language": "follow_visitor",
            "examples": [{"q": "a later section"}],
            "surfaces": {
                "chatbot": {"persona": {"name": "Ada", "avatar": "x.png"}},
                "lang:it": {"persona": {"name": "Ada"}},
            }
        });
        let (profile, truncated) = AiProfile::from_stored(stored).unwrap();
        assert!(truncated.is_empty());
        assert_eq!(profile.brand.voice, "Warm.");
        assert_eq!(profile.language, LanguagePolicy::FollowVisitor);
        assert_eq!(profile.boundaries, BoundaryLayer::default());
        assert_eq!(profile.surfaces["chatbot"].persona.name, "Ada");
        assert_eq!(profile.surfaces["chatbot"].persona.formality, None);
        assert!(profile.surfaces.contains_key("lang:it"));
    }

    #[test]
    fn the_profile_json_round_trips() {
        let profile = full_profile();
        let value = serde_json::to_value(&profile).unwrap();
        assert_eq!(value["language"], json!("follow_visitor"));
        let fixed = serde_json::to_value(LanguagePolicy::Fixed("it".into())).unwrap();
        assert_eq!(fixed, json!({"fixed": "it"}));
        assert_eq!(
            value["surfaces"]["chatbot"]["persona"]["formality"],
            json!("friendly")
        );
        let back: AiProfile = serde_json::from_value(value).unwrap();
        assert_eq!(back, profile);
    }
}
