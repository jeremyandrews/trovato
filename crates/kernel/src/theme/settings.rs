//! The theme settings schema (themes part (b), `docs/design/themes.md`,
//! "Settings schema (part (b))").
//!
//! The kernel defines every option a site owner may set, its type and its
//! bounds, here and only here. A theme says in `theme.toml` which of the
//! structural options it offers, which values of each, which fonts, which
//! palettes, and its defaults; it cannot invent an option. Values are closed
//! Rust enums and fixed steps, never free strings or floats, so a class or a
//! custom property later built from one comes from the enum's own
//! `&'static str`, never from what was stored.
//!
//! Writes go through [`ThemeSettings::validate`], strict: an unknown key, a
//! value outside its enum or step, an option the theme does not offer, or a
//! font pair over the theme's budget is refused. Reads go through
//! [`ThemeSettings::read`], lenient: each stored field that no longer
//! validates is replaced by the theme's default on its own, so one bad field
//! never drops the rest.
//!
//! Uploads (`logo`, `logo_dark`, `header_image`, `favicon`, themes part (j))
//! are the ids of media items of the site. Here only their shape is checked,
//! and that the theme has the slot; whether an id names a usable image of the
//! site needs the database, and is [`super::uploads`]' check, made by every
//! write path and again on every read. Alt text is the media item's own.
//!
//! This part stores and validates settings only. Compiling them into a
//! stylesheet is part (c), palettes and contrast part (d), the font files
//! part (e).

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::uploads::Slot;

/// The version of the stored `{ "v": 1, "values": {…} }` envelope.
pub const SETTINGS_VERSION: u64 = 1;

/// At most this many values of one structural option per theme.
pub const MAX_STRUCTURAL_VALUES: usize = 3;

/// The web font budget of a theme that declares none, in KB.
pub const DEFAULT_FONT_BUDGET_KB: u32 = 120;

/// The largest web font budget a theme may declare, in KB.
pub const MAX_FONT_BUDGET_KB: u32 = 250;

/// How many promoted items the default front page lists unless the theme
/// asks for more titles ([`ThemeSchema::front_page_listing`]).
pub const DEFAULT_FRONT_PAGE_LISTING: i64 = 10;

/// The most titles a theme may ask a `titles` front page to list.
pub const MAX_TITLES_PER_PAGE: u32 = 50;

/// At most this many web font families on a page, a web monospace counted.
pub const MAX_WEB_FAMILIES: usize = 2;

/// A closed enum of string values, serialised as those strings.
macro_rules! closed_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The value as stored and as a class name part.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            /// The value named `text`, if it is one.
            pub fn parse(text: &str) -> Option<Self> {
                match text {
                    $($text => Some($name::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

closed_enum!(
    /// Light, dark, or following the reader's device.
    Scheme { Device => "device", Light => "light", Dark => "dark" }
);

closed_enum!(
    /// The measure: 45, 62 or 75 `ch`.
    LineLength { Narrow => "narrow", Medium => "medium", Wide => "wide" }
);

closed_enum!(
    /// Spacing and line height.
    Density { Airy => "airy", Regular => "regular", Compact => "compact" }
);

closed_enum!(
    /// Where the sidebar sits, if any (`right` is the inline end).
    Sidebar { None => "none", Left => "left", Right => "right" }
);

closed_enum!(
    /// The header's shape. Each theme offers at most three.
    HeaderStyle {
        Plain => "plain",
        Photo => "photo",
        Centered => "centered",
        Bar => "bar",
        Masthead => "masthead",
        Compact => "compact",
        Minimal => "minimal",
    }
);

closed_enum!(
    /// How a list of posts is drawn. Each theme offers at most three.
    PostList {
        Log => "log",
        Cards => "cards",
        Full => "full",
        Dense => "dense",
        Titles => "titles",
        Sections => "sections",
        Grid => "grid",
    }
);

closed_enum!(
    /// Whether lists show each item's image.
    FeaturedImages { On => "on", Off => "off" }
);

closed_enum!(
    /// A front page drawn by the kernel for one theme's design
    /// (`signature` in `theme.toml`). `lead`: the lead story and the two
    /// after it above the list, which leaves them out, and with the sidebar
    /// on, each author's latest story in it. `most_discussed`: the week's
    /// most discussed posts first in the sidebar, when it is on. `project`:
    /// the top level pages of the `docs` menu as cards (`docs_cards`), each
    /// with its opening line, and the posts one heading level down.
    Signature { Lead => "lead", MostDiscussed => "most_discussed", Project => "project" }
);

closed_enum!(
    /// The fonts the kernel knows: the bundled web faces (part (e) ships
    /// them) and the two system stacks.
    FontId {
        AtkinsonHyperlegibleNext => "atkinson-hyperlegible-next",
        Literata => "literata",
        SourceSerif4 => "source-serif-4",
        Fraunces => "fraunces",
        Newsreader => "newsreader",
        PublicSans => "public-sans",
        JetbrainsMono => "jetbrains-mono",
        SystemSans => "system-sans",
        SystemSerif => "system-serif",
    }
);

/// What the kernel knows about one font.
#[derive(Debug, Clone, Copy)]
pub struct FontFace {
    /// A web font (a file the page loads), not a system stack.
    pub web: bool,
    /// A code face: a theme's `font_code`, never a heading or body font.
    pub monospace: bool,
    /// The roman file's size in KB.
    pub roman_kb: u32,
    /// The italic file's size in KB.
    pub italic_kb: u32,
}

impl FontId {
    /// The fonts every theme offers, listed or not.
    pub const ALWAYS: &'static [FontId] = &[
        FontId::AtkinsonHyperlegibleNext,
        FontId::SystemSans,
        FontId::SystemSerif,
    ];

    /// The face's facts. The sizes are those of the files in
    /// `static/fonts/<id>/` in KB of 1000 bytes, rounded up; a test holds
    /// them to the files.
    pub fn face(self) -> FontFace {
        let web = |roman_kb, italic_kb| FontFace {
            web: true,
            monospace: false,
            roman_kb,
            italic_kb,
        };
        match self {
            FontId::AtkinsonHyperlegibleNext => web(49, 53),
            FontId::Literata => web(98, 99),
            FontId::SourceSerif4 => web(77, 60),
            FontId::Fraunces => web(29, 36),
            FontId::Newsreader => web(53, 56),
            FontId::PublicSans => web(34, 36),
            FontId::JetbrainsMono => FontFace {
                monospace: true,
                ..web(93, 0)
            },
            FontId::SystemSans | FontId::SystemSerif => FontFace {
                web: false,
                monospace: false,
                roman_kb: 0,
                italic_kb: 0,
            },
        }
    }
}

/// The text size multiplier: fixed steps from 1.00 to 1.25, never a free
/// float. Stored as the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextSize(u8);

impl TextSize {
    /// Every step, in hundredths.
    pub const STEPS: [u8; 6] = [100, 105, 110, 115, 120, 125];

    /// The reader's own default.
    pub const ONE: TextSize = TextSize(100);

    /// The step `value` is, if it is one.
    pub fn from_f64(value: f64) -> Option<Self> {
        Self::STEPS
            .iter()
            .copied()
            .find(|step| (f64::from(*step) / 100.0 - value).abs() < 1e-9)
            .map(TextSize)
    }

    /// The multiplier.
    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 100.0
    }

    /// The multiplier in hundredths (100 to 125), the integer the stylesheet
    /// compiler formats (`theme::compile`).
    pub fn hundredths(self) -> u8 {
        self.0
    }
}

impl Serialize for TextSize {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.as_f64())
    }
}

impl<'de> Deserialize<'de> for TextSize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        TextSize::from_f64(value).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "text size {value} is not one of 1.00, 1.05, 1.10, 1.15, 1.20, 1.25"
            ))
        })
    }
}

pub use super::palette::Palette;

/// `[options]` in `theme.toml`: which structural options the theme offers,
/// with which values, and which fonts. An option left out is not offered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestOptions {
    pub sidebar: Option<Vec<Sidebar>>,
    pub fonts: Option<Vec<FontId>>,
    pub header_style: Option<Vec<HeaderStyle>>,
    pub post_list: Option<Vec<PostList>>,
    pub featured_images: Option<Vec<FeaturedImages>>,
}

/// `[defaults]` in `theme.toml`. Also the shape of a settings write: every
/// option a site owner may set, each optional.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsInput {
    pub scheme: Option<Scheme>,
    pub palette: Option<String>,
    pub accent: Option<String>,
    /// `""` for off, or a [`CustomPalette`] object; checked into one by
    /// [`ThemeSettings::validate`].
    pub custom_palette: Option<Value>,
    pub font_heading: Option<FontId>,
    pub font_body: Option<FontId>,
    pub text_size: Option<TextSize>,
    pub line_length: Option<LineLength>,
    pub density: Option<Density>,
    pub sidebar: Option<Sidebar>,
    pub header_style: Option<HeaderStyle>,
    pub post_list: Option<PostList>,
    pub featured_images: Option<FeaturedImages>,
    /// The slim bar with Menu and Back to top once the header has
    /// scrolled away (`sticky_bar`); off unless a theme or owner turns it on.
    pub sticky_bar: Option<bool>,
    /// Code in the device's monospace font, giving up the theme's web one.
    pub system_code_font: Option<bool>,
    /// The media item of the site's logo; an owner's to set, never a theme's
    /// (`theme::uploads`), as are the four below.
    pub logo: Option<String>,
    /// The media item of the logo for dark mode.
    pub logo_dark: Option<String>,
    /// The media item of the header image, in a theme with a `photo` header.
    pub header_image: Option<String>,
    /// The media item of the favicon.
    pub favicon: Option<String>,
    /// The header image says nothing the page does not: it prints `alt=""`.
    pub header_image_decorative: Option<bool>,
}

impl SettingsInput {
    /// The value given for `slot`.
    fn image(&self, slot: Slot) -> Option<&str> {
        match slot {
            Slot::Logo => &self.logo,
            Slot::LogoDark => &self.logo_dark,
            Slot::HeaderImage => &self.header_image,
            Slot::Favicon => &self.favicon,
        }
        .as_deref()
    }
}

/// The options a theme offers once its manifest and its base are combined.
/// An empty structural list means the option is not offered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThemeOptions {
    pub sidebar: Vec<Sidebar>,
    pub fonts: Vec<FontId>,
    pub header_style: Vec<HeaderStyle>,
    pub post_list: Vec<PostList>,
    pub featured_images: Vec<FeaturedImages>,
}

impl Default for ThemeOptions {
    fn default() -> Self {
        Self {
            sidebar: Vec::new(),
            fonts: FontId::ALWAYS.to_vec(),
            header_style: Vec::new(),
            post_list: Vec::new(),
            featured_images: Vec::new(),
        }
    }
}

/// Everything settings are checked against: the theme's options, palettes,
/// defaults and font budget, after inheritance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThemeSchema {
    pub options: ThemeOptions,
    pub palettes: Vec<Palette>,
    pub defaults: ThemeSettings,
    /// The web font budget, in KB.
    pub font_budget_kb: u32,
    /// The theme's code face, when it is a web font (`font_code`).
    pub font_code: Option<FontId>,
    /// How many titles a `titles` front page lists (`titles_per_page`);
    /// `None` keeps the kernel's ten, as for every other list.
    pub titles_per_page: Option<u32>,
    /// Its front page signature, when the kernel draws one.
    pub signature: Option<Signature>,
    /// Whether the theme's front page draws its lead item's photo
    /// (`lead_photo`), which a `photo` header style then lifts out of the
    /// list ([`ThemeSchema::lifts_lead_photo`]).
    pub lead_photo: bool,
    /// Its breakpoints, gap scale and colour tokens, which display settings
    /// are checked against (`theme::tokens`).
    pub tokens: super::tokens::ThemeTokens,
}

impl ThemeSchema {
    /// The palette `settings` chose; `None` for a theme without palettes.
    pub fn palette(&self, settings: &ThemeSettings) -> Option<&Palette> {
        let id = settings.palette.as_deref()?;
        self.palettes.iter().find(|p| p.id == id)
    }

    /// How many promoted items the default front page lists with
    /// `settings`: the theme's `titles_per_page` for a `titles` list when
    /// it declares one, the kernel's ten otherwise, so a theme that offers
    /// `titles` without asking for more keeps the listing it had.
    pub fn front_page_listing(&self, settings: &ThemeSettings) -> i64 {
        match (settings.post_list, self.titles_per_page) {
            (Some(PostList::Titles), Some(n)) => i64::from(n),
            _ => DEFAULT_FRONT_PAGE_LISTING,
        }
    }

    /// Whether the default front page lifts its lead item out of the list
    /// for the theme to draw as a photo: only a theme that says it draws one
    /// (`lead_photo`), with the `photo` header style chosen. Any other theme
    /// that offers `photo` keeps its lead in the list.
    pub fn lifts_lead_photo(&self, settings: &ThemeSettings) -> bool {
        self.lead_photo && settings.header_style == Some(HeaderStyle::Photo)
    }
}

impl Default for ThemeSchema {
    /// # Panics
    /// Panics if the built-in colours fail validation, which the stock palette test checks.
    fn default() -> Self {
        static STOCK: std::sync::LazyLock<Palette> = std::sync::LazyLock::new(|| {
            const ACCENT: &str = "#6366f1";
            // Only these constants reach this initializer.
            #[allow(clippy::expect_used)]
            let mut palette = super::derive::derive(&CustomPalette {
                page: "#f8fafc".into(),
                text: "#0f172a".into(),
                accent: ACCENT.into(),
            })
            .expect("stock colours must pass the palette rules")
            .palette;
            // Stock's cards and header have always been white on the page,
            // where derived surfaces step darker; the accent is adjusted to them again.
            let white = super::colour::Oklch {
                l: 1.0,
                c: 0.0,
                h: 0.0,
            };
            palette.light.surface = white;
            palette.light.surface_header = white;
            palette.light.accent = super::accent::adjust(&palette, Some(ACCENT)).light.accent;
            palette.id = "stock".into();
            palette.name = "Stock".into();
            palette
        });
        Self {
            options: ThemeOptions::default(),
            palettes: vec![STOCK.clone()],
            defaults: ThemeSettings {
                palette: Some(STOCK.id.clone()),
                // Stock was light only, so a site that chose nothing stays light.
                scheme: Scheme::Light,
                ..ThemeSettings::kernel_defaults()
            },
            font_budget_kb: DEFAULT_FONT_BUDGET_KB,
            font_code: None,
            titles_per_page: None,
            signature: None,
            lead_photo: false,
            tokens: super::tokens::ThemeTokens::default(),
        }
    }
}

/// One site's settings for one theme, every option resolved.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThemeSettings {
    pub scheme: Scheme,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    /// `None` is the palette's own accent, stored as `""` so that choosing it
    /// survives a theme whose default names an accent.
    #[serde(serialize_with = "accent_or_empty")]
    pub accent: Option<String>,
    /// The owner's own colours, replacing the palette's tokens in both
    /// modes; `None`, stored as `""`, is the chosen palette.
    #[serde(serialize_with = "custom_palette_or_empty")]
    pub custom_palette: Option<CustomPalette>,
    pub font_heading: FontId,
    pub font_body: FontId,
    pub text_size: TextSize,
    pub line_length: LineLength,
    pub density: Density,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar: Option<Sidebar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_style: Option<HeaderStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_list: Option<PostList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub featured_images: Option<FeaturedImages>,
    /// Whether the page shows the sticky bar (Menu, a region, Back to
    /// top) once its header has scrolled out of view. Off unless the theme
    /// or the owner turns it on; always stored, so an owner's "off" holds
    /// over a theme whose default is on.
    #[serde(default)]
    pub sticky_bar: bool,
    /// Code uses the device's monospace font, so that the heading and the
    /// body may be two web families in a theme with a `font_code`; stored
    /// only when on. The customise screen sets it, no control of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub system_code_font: bool,
    /// The media item of the logo, `None` for the site's name in type. That
    /// it is usable is `theme::uploads`' check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<Uuid>,
    /// The media item of the logo for dark mode, `None` for the site's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo_dark: Option<Uuid>,
    /// The media item of the header image, which the `photo` header prints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_image: Option<Uuid>,
    /// The media item of the favicon, `None` for the kernel's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<Uuid>,
    /// The header image prints `alt=""`; stored only when on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub header_image_decorative: bool,
}

fn accent_or_empty<S: serde::Serializer>(
    accent: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(accent.as_deref().unwrap_or(""))
}

fn custom_palette_or_empty<S: serde::Serializer>(
    custom: &Option<CustomPalette>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match custom {
        Some(custom) => custom.serialize(serializer),
        None => serializer.serialize_str(""),
    }
}

/// `custom_palette`: an owner's own light mode page, text and accent, each
/// `#rrggbb`, from which `theme::derive` makes both modes' tokens.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomPalette {
    pub page: String,
    pub text: String,
    pub accent: String,
}

/// Why a write, or a manifest, was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SettingsError {
    /// The option at fault, when there is one.
    pub field: Option<String>,
    pub message: String,
}

impl SettingsError {
    pub(super) fn field(field: &str, message: impl Into<String>) -> Self {
        Self {
            field: Some(field.to_string()),
            message: message.into(),
        }
    }

    fn whole(message: impl Into<String>) -> Self {
        Self {
            field: None,
            message: message.into(),
        }
    }
}

/// One stored field a read could not use, and what it did instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadIssue {
    /// The stored key.
    pub field: String,
    /// What was wrong and what was used.
    pub message: String,
}

/// The option names a settings value may hold.
pub const FIELDS: &[&str] = &[
    "scheme",
    "palette",
    "accent",
    "custom_palette",
    "font_heading",
    "font_body",
    "text_size",
    "line_length",
    "density",
    "sidebar",
    "header_style",
    "post_list",
    "featured_images",
    "sticky_bar",
    "system_code_font",
    "logo",
    "logo_dark",
    "header_image",
    "favicon",
    HEADER_IMAGE_DECORATIVE,
];

/// The setting that says the header image is decoration.
pub const HEADER_IMAGE_DECORATIVE: &str = "header_image_decorative";

/// `#rrggbb`, lowercased.
pub(crate) fn parse_accent(value: &str) -> Option<String> {
    let hex = value.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_lowercase()))
}

/// Whether `id` may be a palette id.
pub fn is_palette_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The distinct web font families among `fonts`.
pub fn web_families(fonts: &[FontId]) -> usize {
    fonts
        .iter()
        .filter(|f| f.face().web)
        .collect::<HashSet<_>>()
        .len()
}

/// The KB a heading and body pair loads, with the code face when it is a
/// web font: the heading's roman, the body's roman and italic (no
/// synthesised oblique for body text), the code face's roman. A file two
/// roles share counts once.
pub fn font_kb(heading: FontId, body: FontId, code: Option<FontId>) -> u32 {
    let mut files: HashSet<(FontId, bool)> = HashSet::new();
    files.insert((heading, false));
    files.insert((body, false));
    files.insert((body, true));
    if let Some(code) = code {
        files.insert((code, false));
    }
    files
        .into_iter()
        .map(|(font, italic)| {
            let face = font.face();
            match (face.web, italic) {
                (false, _) => 0,
                (true, false) => face.roman_kb,
                (true, true) => face.italic_kb,
            }
        })
        .sum()
}

/// Whether `heading`, `body` and a theme's web `code` face are more web
/// families than a page may load.
pub fn over_web_families(heading: FontId, body: FontId, code: FontId) -> bool {
    web_families(&[heading, body, code]) > MAX_WEB_FAMILIES
}

/// Whether the fonts of `settings` fit `schema`: at most two web families
/// with the theme's web code face counted unless the settings give it up,
/// and within the font budget.
fn check_fonts(schema: &ThemeSchema, settings: &ThemeSettings) -> Result<(), SettingsError> {
    let (heading, body) = (settings.font_heading, settings.font_body);
    let code = schema.font_code.filter(|_| !settings.system_code_font);
    let mut faces = vec![heading, body];
    faces.extend(code);
    let families = web_families(&faces);
    if families > MAX_WEB_FAMILIES {
        return Err(SettingsError::field(
            "font_body",
            format!(
                "These fonts load {families} web font families with the theme's code font; \
                 at most {MAX_WEB_FAMILIES} may load on a page."
            ),
        ));
    }
    let kb = font_kb(heading, body, code);
    if kb > schema.font_budget_kb {
        return Err(SettingsError::field(
            "font_body",
            format!(
                "These fonts load {kb} KB, over this theme's font budget of {} KB.",
                schema.font_budget_kb
            ),
        ));
    }
    Ok(())
}

/// One value checked against the values a theme offers for its option.
fn offered<T: Copy + PartialEq>(
    field: &str,
    value: T,
    list: &[T],
    text: fn(T) -> &'static str,
) -> Result<T, SettingsError> {
    if list.is_empty() {
        return Err(SettingsError::field(
            field,
            format!("This theme does not offer the {field} option."),
        ));
    }
    if list.contains(&value) {
        Ok(value)
    } else {
        let names: Vec<&str> = list.iter().map(|v| text(*v)).collect();
        Err(SettingsError::field(
            field,
            format!(
                "This theme does not offer {field} {}; it offers {}.",
                text(value),
                names.join(", ")
            ),
        ))
    }
}

fn check_palette(schema: &ThemeSchema, id: &str) -> Result<String, SettingsError> {
    if schema.palettes.iter().any(|p| p.id == id) {
        return Ok(id.to_string());
    }
    let names: Vec<&str> = schema.palettes.iter().map(|p| p.id.as_str()).collect();
    Err(SettingsError::field(
        "palette",
        if names.is_empty() {
            "This theme offers no palettes.".to_string()
        } else {
            format!(
                "This theme has no palette {id}; it has {}.",
                names.join(", ")
            )
        },
    ))
}

fn check_accent(value: &str) -> Result<Option<String>, SettingsError> {
    if value.is_empty() {
        return Ok(None);
    }
    parse_accent(value).map(Some).ok_or_else(|| {
        SettingsError::field(
            "accent",
            "The accent must be a colour written #rrggbb, or empty for the palette's own.",
        )
    })
}

/// `""` is off; otherwise exactly `page`, `text` and `accent`, each
/// `#rrggbb`, lowercased, on a theme with palettes. Whether the colours can
/// be made readable is [`ThemeSettings::validate`]'s check, made on writes
/// only.
fn check_custom_palette(
    schema: &ThemeSchema,
    value: &Value,
) -> Result<Option<CustomPalette>, SettingsError> {
    if value.as_str() == Some("") {
        return Ok(None);
    }
    // Such a theme, based directly on stock and declaring none, draws fixed
    // colours of its own, which no palette's tokens are checked against.
    if schema.palettes.is_empty() {
        return Err(SettingsError::field(
            "custom_palette",
            "This theme offers no palettes, so it takes no colours of your own.",
        ));
    }
    let refused = || {
        SettingsError::field(
            "custom_palette",
            "Your own colours must be a page, a text and an accent colour, each written \
             #rrggbb, or empty for the palette's.",
        )
    };
    // Serde would also take a sequence of three for the struct; only the
    // named form is stored.
    if !value.is_object() {
        return Err(refused());
    }
    let own: CustomPalette = serde_json::from_value(value.clone()).map_err(|_| refused())?;
    let colour = |hex: &str| parse_accent(hex).ok_or_else(refused);
    Ok(Some(CustomPalette {
        page: colour(&own.page)?,
        text: colour(&own.text)?,
        accent: colour(&own.accent)?,
    }))
}

/// An upload setting's value as the id it must be, on a theme with the slot.
fn check_image(schema: &ThemeSchema, slot: Slot, value: &str) -> Result<Uuid, SettingsError> {
    if !slot.offered(&schema.options) {
        return Err(SettingsError::field(slot.key(), slot.not_offered()));
    }
    value.parse().map_err(|_| {
        SettingsError::field(
            slot.key(),
            format!("{} must be the id of a media item.", slot.label()),
        )
    })
}

fn check_font(schema: &ThemeSchema, field: &str, font: FontId) -> Result<FontId, SettingsError> {
    if font.face().monospace {
        return Err(SettingsError::field(
            field,
            format!(
                "{} is a code font, not a heading or body font.",
                font.as_str()
            ),
        ));
    }
    offered(field, font, &schema.options.fonts, FontId::as_str)
}

impl ThemeSettings {
    /// The kernel's own defaults, the stock theme's settings.
    pub fn kernel_defaults() -> Self {
        Self {
            scheme: Scheme::Device,
            palette: None,
            accent: None,
            custom_palette: None,
            font_heading: FontId::SystemSans,
            font_body: FontId::SystemSans,
            text_size: TextSize::ONE,
            line_length: LineLength::Medium,
            density: Density::Regular,
            sidebar: None,
            header_style: None,
            post_list: None,
            featured_images: None,
            sticky_bar: false,
            system_code_font: false,
            logo: None,
            logo_dark: None,
            header_image: None,
            favicon: None,
            header_image_decorative: false,
        }
    }

    /// Check a settings write for a theme and return what to store: every
    /// option resolved, an option the write leaves out taking the theme's
    /// default. Refuses an unknown key, a value outside its enum or step, an
    /// option or value the theme does not offer, an unknown palette, a
    /// malformed accent, own colours that are malformed or cannot be made
    /// readable, a code font as a heading or body font, and a font pair over
    /// two web families or over the theme's budget.
    pub fn validate(schema: &ThemeSchema, raw: &Value) -> Result<Self, SettingsError> {
        let Some(object) = raw.as_object() else {
            return Err(SettingsError::whole("Theme settings must be an object."));
        };
        if let Some((key, _)) = object.iter().find(|(_, value)| value.is_null()) {
            return Err(SettingsError::field(
                key,
                format!("{key} may not be null; leave it out for the theme's default."),
            ));
        }
        let input: SettingsInput = serde_json::from_value(raw.clone())
            .map_err(|e| SettingsError::whole(format!("The theme settings are not valid: {e}")))?;
        let out = Self::from_input(schema, &input, &schema.defaults)?;
        if let Some(own) = &out.custom_palette {
            super::derive::derive(own).map_err(|e| SettingsError::field("custom_palette", e))?;
        }
        Ok(out)
    }

    /// `input` over `base`, every value checked against `schema`.
    pub(crate) fn from_input(
        schema: &ThemeSchema,
        input: &SettingsInput,
        base: &ThemeSettings,
    ) -> Result<Self, SettingsError> {
        let out = Self::from_input_fields(schema, input, base)?;
        check_fonts(schema, &out)?;
        Ok(out)
    }

    /// [`Self::from_input`] without the font pair check, which a read makes
    /// once every field is in.
    fn from_input_fields(
        schema: &ThemeSchema,
        input: &SettingsInput,
        base: &ThemeSettings,
    ) -> Result<Self, SettingsError> {
        let mut out = base.clone();
        if let Some(v) = input.scheme {
            out.scheme = v;
        }
        if let Some(id) = &input.palette {
            out.palette = Some(check_palette(schema, id)?);
        }
        if let Some(accent) = &input.accent {
            out.accent = check_accent(accent)?;
        }
        if let Some(own) = &input.custom_palette {
            out.custom_palette = check_custom_palette(schema, own)?;
        }
        if let Some(v) = input.font_heading {
            out.font_heading = check_font(schema, "font_heading", v)?;
        }
        if let Some(v) = input.font_body {
            out.font_body = check_font(schema, "font_body", v)?;
        }
        if let Some(v) = input.text_size {
            out.text_size = v;
        }
        if let Some(v) = input.line_length {
            out.line_length = v;
        }
        if let Some(v) = input.density {
            out.density = v;
        }
        if let Some(v) = input.sticky_bar {
            out.sticky_bar = v;
        }
        if let Some(v) = input.system_code_font {
            out.system_code_font = v;
        }
        let o = &schema.options;
        if let Some(v) = input.sidebar {
            out.sidebar = Some(offered("sidebar", v, &o.sidebar, Sidebar::as_str)?);
        }
        if let Some(v) = input.header_style {
            out.header_style = Some(offered(
                "header_style",
                v,
                &o.header_style,
                HeaderStyle::as_str,
            )?);
        }
        if let Some(v) = input.post_list {
            out.post_list = Some(offered("post_list", v, &o.post_list, PostList::as_str)?);
        }
        if let Some(v) = input.featured_images {
            out.featured_images = Some(offered(
                "featured_images",
                v,
                &o.featured_images,
                FeaturedImages::as_str,
            )?);
        }
        for slot in Slot::ALL {
            if let Some(value) = input.image(slot) {
                out.set_image(slot, Some(check_image(schema, slot, value)?));
            }
        }
        if let Some(v) = input.header_image_decorative {
            if v && !Slot::HeaderImage.offered(o) {
                return Err(SettingsError::field(
                    HEADER_IMAGE_DECORATIVE,
                    Slot::HeaderImage.not_offered(),
                ));
            }
            out.header_image_decorative = v;
        }
        Ok(out)
    }

    /// The media item stored for `slot`, checked for shape only.
    pub fn image(&self, slot: Slot) -> Option<Uuid> {
        match slot {
            Slot::Logo => self.logo,
            Slot::LogoDark => self.logo_dark,
            Slot::HeaderImage => self.header_image,
            Slot::Favicon => self.favicon,
        }
    }

    /// Put `id` in `slot`.
    pub(super) fn set_image(&mut self, slot: Slot, id: Option<Uuid>) {
        *match slot {
            Slot::Logo => &mut self.logo,
            Slot::LogoDark => &mut self.logo_dark,
            Slot::HeaderImage => &mut self.header_image,
            Slot::Favicon => &mut self.favicon,
        } = id;
    }

    /// The value to store: `{ "v": 1, "values": {…} }`.
    pub fn to_stored(&self) -> Value {
        serde_json::json!({ "v": SETTINGS_VERSION, "values": self })
    }

    /// Read a stored value for a theme, leniently: each field that no longer
    /// validates (a kernel release narrowed a bound, the theme dropped a
    /// palette or an option) is the theme's default, on its own; an unknown
    /// key is ignored; a font pair that no longer fits is the theme's
    /// default pair. Returns the settings and what it could not use.
    pub fn read(schema: &ThemeSchema, stored: &Value) -> (Self, Vec<ReadIssue>) {
        let mut out = schema.defaults.clone();
        let mut issues = Vec::new();
        let Some(values) = stored.get("values").and_then(Value::as_object) else {
            issues.push(ReadIssue {
                field: String::new(),
                message: "the stored settings have no values object; the theme's defaults \
                          are used"
                    .to_string(),
            });
            return (out, issues);
        };
        for (key, value) in values {
            if !FIELDS.contains(&key.as_str()) {
                issues.push(ReadIssue {
                    field: key.clone(),
                    message: format!("unknown setting {key} ignored"),
                });
                continue;
            }
            if value.is_null() {
                issues.push(ReadIssue {
                    field: key.clone(),
                    message: format!("stored {key} is null; the theme's default is used"),
                });
                continue;
            }
            let one = serde_json::json!({ key.clone(): value.clone() });
            let result = serde_json::from_value::<SettingsInput>(one)
                .map_err(|e| SettingsError::field(key, e.to_string()))
                .and_then(|input| Self::from_input_fields(schema, &input, &out));
            match result {
                Ok(next) => out = next,
                Err(e) => issues.push(ReadIssue {
                    field: key.clone(),
                    message: format!(
                        "stored {key} {value} no longer validates ({e}); the theme's default \
                         is used"
                    ),
                }),
            }
        }
        if let Err(e) = check_fonts(schema, &out) {
            out.font_heading = schema.defaults.font_heading;
            out.font_body = schema.defaults.font_body;
            out.system_code_font = schema.defaults.system_code_font;
            issues.push(ReadIssue {
                field: "font_body".to_string(),
                message: format!("stored fonts no longer fit ({e}); the theme's fonts are used"),
            });
        }
        (out, issues)
    }

    /// The `<body>` classes of the structural values, one per option
    /// `options` declares, each built from the enum's own text, then
    /// `theme-sticky-bar` when the sticky bar is on.
    pub fn body_classes(&self, options: &ThemeOptions) -> Vec<String> {
        fn class<T: Copy + PartialEq>(
            prefix: &str,
            value: Option<T>,
            offered: &[T],
            text: fn(T) -> &'static str,
        ) -> Option<String> {
            value
                .filter(|v| offered.contains(v))
                .map(|v| format!("theme-{prefix}--{}", text(v)))
        }
        let o = options;
        [
            class("sidebar", self.sidebar, &o.sidebar, Sidebar::as_str),
            class(
                "header",
                self.header_style,
                &o.header_style,
                HeaderStyle::as_str,
            ),
            class("list", self.post_list, &o.post_list, PostList::as_str),
            class(
                "images",
                self.featured_images,
                &o.featured_images,
                FeaturedImages::as_str,
            ),
        ]
        .into_iter()
        .flatten()
        .chain(self.sticky_bar.then(|| "theme-sticky-bar".to_string()))
        .collect()
    }

    /// The stored values as a map, for display and tests.
    pub fn values(&self) -> BTreeMap<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map.into_iter().collect(),
            _ => BTreeMap::new(),
        }
    }
}

/// Every structural list in `options`, by name, for the checks shared by
/// manifests: at most three values, none twice.
fn structural_lists(options: &ManifestOptions) -> Vec<(&'static str, Vec<&'static str>)> {
    fn names<T: Copy>(
        list: &Option<Vec<T>>,
        text: fn(T) -> &'static str,
    ) -> Option<Vec<&'static str>> {
        list.as_ref().map(|l| l.iter().map(|v| text(*v)).collect())
    }
    [
        ("sidebar", names(&options.sidebar, Sidebar::as_str)),
        (
            "header_style",
            names(&options.header_style, HeaderStyle::as_str),
        ),
        ("post_list", names(&options.post_list, PostList::as_str)),
        (
            "featured_images",
            names(&options.featured_images, FeaturedImages::as_str),
        ),
    ]
    .into_iter()
    .filter_map(|(name, list)| list.map(|l| (name, l)))
    .collect()
}

/// A narrowed list: `child` when it is given, which must then be within
/// `base` unless `base_is_stock`, and `base` otherwise.
fn narrow<T: Copy + PartialEq>(
    field: &str,
    base: &[T],
    child: &Option<Vec<T>>,
    base_is_stock: bool,
    text: fn(T) -> &'static str,
) -> Result<Vec<T>, String> {
    let Some(child) = child else {
        return Ok(base.to_vec());
    };
    if !base_is_stock {
        if base.is_empty() && !child.is_empty() {
            return Err(format!(
                "it adds the option {field}, which its base does not offer"
            ));
        }
        if let Some(extra) = child.iter().find(|v| !base.contains(v)) {
            return Err(format!(
                "it adds {field} {}, which its base does not offer",
                text(*extra)
            ));
        }
    }
    Ok(child.clone())
}

/// What `theme.toml` says about settings, before inheritance.
#[derive(Debug, Clone, Default)]
pub struct ManifestSettings {
    pub options: ManifestOptions,
    pub defaults: SettingsInput,
    pub palettes: Vec<Palette>,
    pub font_budget_kb: Option<u32>,
    pub font_budget_reason: String,
    pub font_code: Option<FontId>,
    /// `titles_per_page`.
    pub titles_per_page: Option<u32>,
    /// `signature`.
    pub signature: Option<Signature>,
    /// `lead_photo`.
    pub lead_photo: Option<bool>,
    /// `[breakpoints]`, `[gap_scale]` and `color_tokens`.
    pub tokens: super::tokens::ManifestTokens,
}

impl ManifestSettings {
    /// The checks a manifest passes on its own, whatever its base: at most
    /// three values per structural option and none twice, palette ids that
    /// are ids and unique, a budget within bounds and explained when over the
    /// default, a code face that is one.
    pub fn check(&self) -> Result<(), String> {
        if self.defaults.custom_palette.is_some() {
            return Err(
                "[defaults] custom_palette is the owner's to set; a theme offers palettes".into(),
            );
        }
        // A theme ships its own files; an upload is the site's.
        if Slot::ALL.iter().any(|s| self.defaults.image(*s).is_some())
            || self.defaults.header_image_decorative.is_some()
        {
            return Err("[defaults] may not name an uploaded image; those are the owner's".into());
        }
        for (name, list) in structural_lists(&self.options) {
            if list.is_empty() {
                return Err(format!("[options] {name} lists no value"));
            }
            if list.len() > MAX_STRUCTURAL_VALUES {
                return Err(format!(
                    "[options] {name} lists {} values; at most {MAX_STRUCTURAL_VALUES}",
                    list.len()
                ));
            }
            let distinct: HashSet<_> = list.iter().collect();
            if distinct.len() != list.len() {
                return Err(format!("[options] {name} lists a value twice"));
            }
        }
        if let Some(fonts) = &self.options.fonts
            && let Some(code) = fonts.iter().find(|f| f.face().monospace)
        {
            return Err(format!(
                "[options] fonts lists {}, a code font; name it as font_code",
                code.as_str()
            ));
        }
        let mut ids = HashSet::new();
        for palette in &self.palettes {
            if !is_palette_id(&palette.id) {
                return Err(format!("palette id {:?} is not an id", palette.id));
            }
            if !ids.insert(palette.id.as_str()) {
                return Err(format!("palette {} is listed twice", palette.id));
            }
        }
        if let Some(kb) = self.font_budget_kb {
            if kb > MAX_FONT_BUDGET_KB {
                return Err(format!(
                    "font_budget_kb {kb} is over the most a theme may declare, \
                     {MAX_FONT_BUDGET_KB}"
                ));
            }
            if kb > DEFAULT_FONT_BUDGET_KB && self.font_budget_reason.trim().is_empty() {
                return Err(format!(
                    "font_budget_kb {kb} is over {DEFAULT_FONT_BUDGET_KB} without a \
                     font_budget_reason"
                ));
            }
        }
        if let Some(n) = self.titles_per_page
            && !(1..=MAX_TITLES_PER_PAGE).contains(&n)
        {
            return Err(format!(
                "titles_per_page {n} is outside 1 to {MAX_TITLES_PER_PAGE}"
            ));
        }
        if let Some(code) = self.font_code
            && !code.face().monospace
        {
            return Err(format!("font_code {} is not a code font", code.as_str()));
        }
        Ok(())
    }

    /// This manifest over its base's schema (`base` is the stock schema for
    /// a theme with no base): options narrowed, palettes added, defaults
    /// changed. A theme whose base is another theme may not add an option
    /// or a value its base does not offer, nor reuse a palette id; every
    /// default the manifest names must be within its own lists.
    pub fn apply(&self, base: &ThemeSchema, base_is_stock: bool) -> Result<ThemeSchema, String> {
        self.check()?;
        let o = &self.options;
        let b = &base.options;
        let mut fonts = narrow("fonts", &b.fonts, &o.fonts, base_is_stock, FontId::as_str)?;
        for always in FontId::ALWAYS {
            if !fonts.contains(always) {
                fonts.push(*always);
            }
        }
        let options = ThemeOptions {
            sidebar: narrow(
                "sidebar",
                &b.sidebar,
                &o.sidebar,
                base_is_stock,
                Sidebar::as_str,
            )?,
            fonts,
            header_style: narrow(
                "header_style",
                &b.header_style,
                &o.header_style,
                base_is_stock,
                HeaderStyle::as_str,
            )?,
            post_list: narrow(
                "post_list",
                &b.post_list,
                &o.post_list,
                base_is_stock,
                PostList::as_str,
            )?,
            featured_images: narrow(
                "featured_images",
                &b.featured_images,
                &o.featured_images,
                base_is_stock,
                FeaturedImages::as_str,
            )?,
        };
        // A root theme supplies its own stylesheet and colour choices.
        let mut palettes = if base_is_stock {
            Vec::new()
        } else {
            base.palettes.clone()
        };
        for palette in &self.palettes {
            if palettes.iter().any(|p| p.id == palette.id) {
                return Err(format!(
                    "palette {} is already its base's; a child adds palettes, it does not \
                     replace them",
                    palette.id
                ));
            }
            palettes.push(palette.clone());
        }
        let font_budget_kb = self.font_budget_kb.unwrap_or(base.font_budget_kb);
        let font_code = self.font_code.or(base.font_code);
        let titles_per_page = self.titles_per_page.or(base.titles_per_page);
        let signature = self.signature.or(base.signature);
        let lead_photo = self.lead_photo.unwrap_or(base.lead_photo);

        // The inherited defaults, each moved into the narrowed lists: the
        // first value offered when the base's default is no longer offered.
        // A root theme starts from the kernel's, not stock's palette and scheme.
        let kernel = ThemeSettings::kernel_defaults();
        let inherited = if base_is_stock {
            &kernel
        } else {
            &base.defaults
        };
        fn first_or_keep<T: Copy + PartialEq>(current: Option<T>, list: &[T]) -> Option<T> {
            match current {
                Some(v) if list.contains(&v) => Some(v),
                _ => list.first().copied(),
            }
        }
        let fits = |font: FontId| options.fonts.contains(&font);
        let mut defaults = ThemeSettings {
            palette: match &inherited.palette {
                Some(id) if palettes.iter().any(|p| &p.id == id) => Some(id.clone()),
                _ => palettes.first().map(|p| p.id.clone()),
            },
            font_heading: if fits(inherited.font_heading) {
                inherited.font_heading
            } else {
                FontId::SystemSans
            },
            font_body: if fits(inherited.font_body) {
                inherited.font_body
            } else {
                FontId::SystemSans
            },
            sidebar: first_or_keep(inherited.sidebar, &options.sidebar),
            header_style: first_or_keep(inherited.header_style, &options.header_style),
            post_list: first_or_keep(inherited.post_list, &options.post_list),
            featured_images: first_or_keep(inherited.featured_images, &options.featured_images),
            ..inherited.clone()
        };
        let tokens = self.tokens.apply(&base.tokens)?;
        let schema = ThemeSchema {
            options,
            palettes,
            defaults: defaults.clone(),
            font_budget_kb,
            font_code,
            titles_per_page,
            signature,
            lead_photo,
            tokens,
        };
        // The manifest's own defaults, each within its own lists.
        defaults = ThemeSettings::from_input(&schema, &self.defaults, &defaults)
            .map_err(|e| format!("[defaults] {e}"))?;
        Ok(ThemeSchema { defaults, ..schema })
    }
}

/// The most distinct messages [`first_time`] remembers.
const LOGGED_CAP: usize = 10_000;

/// Every message logged once already: a read of the same bad field on every
/// map rebuild says so the first time only.
static LOGGED: std::sync::LazyLock<parking_lot::Mutex<Logged>> =
    std::sync::LazyLock::new(Default::default);

/// The messages logged, and whether the cap has been reached.
#[derive(Debug, Default)]
struct Logged {
    seen: HashSet<String>,
    full: bool,
}

impl Logged {
    /// Whether `message` is new, remembering it while fewer than `cap` are
    /// remembered. Past the cap a new message is not logged (it would be
    /// logged again on every rebuild, there being no room to remember it);
    /// the first one past it logs that further ones are dropped.
    fn first_time(&mut self, message: &str, cap: usize) -> bool {
        if self.seen.contains(message) {
            return false;
        }
        if self.seen.len() >= cap {
            if !self.full {
                self.full = true;
                tracing::warn!(
                    cap,
                    "more distinct theme settings issues than are remembered; further ones \
                     are not logged"
                );
            }
            return false;
        }
        self.seen.insert(message.to_string())
    }
}

/// Whether `message` is new, remembering it (at most [`LOGGED_CAP`]).
pub(crate) fn first_time(message: &str) -> bool {
    LOGGED.lock().first_time(message, LOGGED_CAP)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A theme like the design's Bolina: three structural options, fonts,
    /// two palettes, a declared budget.
    fn bolina() -> ThemeSchema {
        let manifest = ManifestSettings {
            options: ManifestOptions {
                sidebar: Some(vec![Sidebar::None, Sidebar::Right]),
                fonts: Some(vec![FontId::Literata, FontId::SourceSerif4]),
                header_style: Some(vec![HeaderStyle::Plain, HeaderStyle::Photo]),
                post_list: Some(vec![PostList::Log, PostList::Cards, PostList::Full]),
                featured_images: Some(vec![FeaturedImages::On, FeaturedImages::Off]),
            },
            defaults: SettingsInput {
                palette: Some("bonaccia".into()),
                font_heading: Some(FontId::AtkinsonHyperlegibleNext),
                font_body: Some(FontId::Literata),
                post_list: Some(PostList::Log),
                ..Default::default()
            },
            palettes: crate::theme::palette::tests::fixtures()[..2].to_vec(),
            font_budget_kb: Some(250),
            font_budget_reason: "Literata roman and italic".into(),
            font_code: None,
            ..Default::default()
        };
        manifest.apply(&ThemeSchema::default(), true).unwrap()
    }

    #[test]
    fn only_a_theme_that_asks_lists_more_titles_on_its_front_page() {
        let titles = ThemeSettings {
            post_list: Some(PostList::Titles),
            ..ThemeSettings::kernel_defaults()
        };
        let full = ThemeSettings {
            post_list: Some(PostList::Full),
            ..ThemeSettings::kernel_defaults()
        };
        // A theme that offers `titles` and declares nothing keeps ten.
        let offers = ManifestSettings {
            options: ManifestOptions {
                post_list: Some(vec![PostList::Titles, PostList::Full]),
                ..Default::default()
            },
            ..Default::default()
        }
        .apply(&ThemeSchema::default(), true)
        .unwrap();
        assert_eq!(offers.front_page_listing(&titles), 10);
        assert_eq!(ThemeSchema::default().front_page_listing(&titles), 10);

        let asks = ManifestSettings {
            options: ManifestOptions {
                post_list: Some(vec![PostList::Titles, PostList::Full]),
                ..Default::default()
            },
            titles_per_page: Some(30),
            ..Default::default()
        }
        .apply(&ThemeSchema::default(), true)
        .unwrap();
        assert_eq!(asks.front_page_listing(&titles), 30);
        assert_eq!(asks.front_page_listing(&full), 10, "only a titles list");
        // A child inherits it, and may not ask for an unbounded page.
        let child = ManifestSettings::default().apply(&asks, false).unwrap();
        assert_eq!(child.front_page_listing(&titles), 30);
        for n in [0, MAX_TITLES_PER_PAGE + 1] {
            let bad = ManifestSettings {
                titles_per_page: Some(n),
                ..Default::default()
            };
            assert!(bad.apply(&ThemeSchema::default(), true).is_err(), "{n}");
        }
    }

    #[test]
    fn only_a_theme_that_draws_the_lead_photo_lifts_it_out_of_the_list() {
        let photo = ThemeSettings {
            header_style: Some(HeaderStyle::Photo),
            ..ThemeSettings::kernel_defaults()
        };
        let plain = ThemeSettings {
            header_style: Some(HeaderStyle::Plain),
            ..ThemeSettings::kernel_defaults()
        };
        let options = || ManifestOptions {
            header_style: Some(vec![HeaderStyle::Plain, HeaderStyle::Photo]),
            ..Default::default()
        };
        // Offering `photo` (an uploaded header image) is not drawing a lead
        // photo: the front page keeps its lead in the list.
        let offers = ManifestSettings {
            options: options(),
            ..Default::default()
        }
        .apply(&ThemeSchema::default(), true)
        .unwrap();
        assert!(!offers.lifts_lead_photo(&photo));
        assert!(!ThemeSchema::default().lifts_lead_photo(&photo));

        let draws = ManifestSettings {
            options: options(),
            lead_photo: Some(true),
            ..Default::default()
        }
        .apply(&ThemeSchema::default(), true)
        .unwrap();
        assert!(draws.lifts_lead_photo(&photo));
        assert!(!draws.lifts_lead_photo(&plain), "only in the photo style");
        // A child inherits it, and may say it does not draw one.
        let child = ManifestSettings::default().apply(&draws, false).unwrap();
        assert!(child.lifts_lead_photo(&photo));
        let declines = ManifestSettings {
            lead_photo: Some(false),
            ..Default::default()
        }
        .apply(&draws, false)
        .unwrap();
        assert!(!declines.lifts_lead_photo(&photo));
    }

    #[test]
    fn valid_settings_are_accepted_and_the_rest_are_the_defaults() {
        let schema = bolina();
        let settings = ThemeSettings::validate(
            &schema,
            &json!({
                "scheme": "dark",
                "palette": "burrasca",
                "accent": "#AA3300",
                "text_size": 1.15,
                "sidebar": "right",
                "post_list": "cards",
                "font_body": "source-serif-4",
            }),
        )
        .unwrap();
        assert_eq!(settings.scheme, Scheme::Dark);
        assert_eq!(settings.palette.as_deref(), Some("burrasca"));
        assert_eq!(settings.accent.as_deref(), Some("#aa3300"));
        assert_eq!(settings.text_size, TextSize::from_f64(1.15).unwrap());
        assert_eq!(settings.sidebar, Some(Sidebar::Right));
        assert_eq!(settings.post_list, Some(PostList::Cards));
        assert_eq!(settings.font_body, FontId::SourceSerif4);
        assert_eq!(
            settings.font_heading,
            FontId::AtkinsonHyperlegibleNext,
            "left out: the theme's default"
        );
        assert_eq!(settings.header_style, Some(HeaderStyle::Plain));
        assert_eq!(settings.line_length, LineLength::Medium);

        let stored = settings.to_stored();
        assert_eq!(stored["v"], json!(1));
        assert_eq!(stored["values"]["text_size"], json!(1.15));
        let (read, issues) = ThemeSettings::read(&schema, &stored);
        assert_eq!(read, settings, "what is stored reads back the same");
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn writes_refuse_unknown_keys_out_of_range_steps_and_unoffered_options() {
        let schema = bolina();
        let refused = |raw: Value| ThemeSettings::validate(&schema, &raw).unwrap_err();

        let e = refused(json!({ "colour": "red" }));
        assert!(e.message.contains("unknown field"), "{e}");
        // A key from the upload options part (j) owns is unknown here.
        let e = refused(json!({ "logo_alt": "A boat" }));
        assert!(e.message.contains("unknown field"), "{e}");
        let e = refused(json!({ "text_size": 1.3 }));
        assert!(e.message.contains("text size"), "{e}");
        let e = refused(json!({ "text_size": 1.07 }));
        assert!(e.message.contains("text size"), "{e}");
        let e = refused(json!({ "scheme": "sepia" }));
        assert!(e.message.contains("unknown variant"), "{e}");
        let e = refused(json!({ "post_list": "grid" }));
        assert_eq!(e.field.as_deref(), Some("post_list"));
        assert!(e.message.contains("log, cards, full"), "{e}");
        let e = refused(json!({ "sidebar": "left" }));
        assert_eq!(e.field.as_deref(), Some("sidebar"));
        let e = refused(json!({ "font_heading": "fraunces" }));
        assert_eq!(e.field.as_deref(), Some("font_heading"));
        let e = refused(json!({ "font_body": "jetbrains-mono" }));
        assert!(e.message.contains("code font"), "{e}");
        let e = refused(json!({ "palette": "nebbia" }));
        assert!(e.message.contains("bonaccia, burrasca"), "{e}");
        let e = refused(json!({ "accent": "red" }));
        assert_eq!(e.field.as_deref(), Some("accent"));
        let e = refused(json!(["scheme"]));
        assert!(e.message.contains("object"), "{e}");

        // The stock theme offers no structural option at all.
        let stock = ThemeSchema::default();
        let e = ThemeSettings::validate(&stock, &json!({ "header_style": "plain" })).unwrap_err();
        assert!(
            e.message.contains("does not offer the header_style option"),
            "{e}"
        );
        assert!(ThemeSettings::validate(&stock, &json!({ "scheme": "light" })).is_ok());
    }

    #[test]
    fn a_font_pair_over_the_budget_or_over_two_web_families_is_refused() {
        // At the default budget, 120 KB: Literata roman and italic are 197.
        let mut schema = bolina();
        schema.font_budget_kb = DEFAULT_FONT_BUDGET_KB;
        let e = ThemeSettings::validate(
            &schema,
            &json!({ "font_heading": "system-serif", "font_body": "literata" }),
        )
        .unwrap_err();
        assert!(e.message.contains("over this theme's font budget"), "{e}");
        // A system pair loads nothing.
        assert!(
            ThemeSettings::validate(
                &schema,
                &json!({ "font_heading": "system-serif", "font_body": "system-sans" }),
            )
            .is_ok()
        );

        // Two web families plus the theme's web code face is three.
        let mut schema = bolina();
        schema.font_code = Some(FontId::JetbrainsMono);
        schema.font_budget_kb = MAX_FONT_BUDGET_KB;
        let e = ThemeSettings::validate(
            &schema,
            &json!({ "font_heading": "atkinson-hyperlegible-next", "font_body": "source-serif-4" }),
        )
        .unwrap_err();
        assert!(e.message.contains("3 web font families"), "{e}");
        // Unless the write gives up the code face, whose file is then not
        // counted against the budget either.
        schema.font_budget_kb = 49 + 77 + 60;
        let fonts = json!({
            "font_heading": "atkinson-hyperlegible-next", "font_body": "source-serif-4",
            "system_code_font": true,
        });
        let saved = ThemeSettings::validate(&schema, &fonts).unwrap();
        assert_eq!(
            ThemeSettings::read(&schema, &saved.to_stored()),
            (saved, vec![])
        );
        schema.font_budget_kb = MAX_FONT_BUDGET_KB;
        // The same family for both leaves two.
        assert!(
            ThemeSettings::validate(
                &schema,
                &json!({ "font_heading": "source-serif-4", "font_body": "source-serif-4" }),
            )
            .is_ok()
        );
        assert_eq!(
            web_families(&[FontId::Literata, FontId::Literata, FontId::SystemSans]),
            1
        );
        assert_eq!(
            font_kb(FontId::Literata, FontId::Literata, None),
            98 + 99,
            "a roman two roles share counts once"
        );
    }

    #[test]
    fn a_read_replaces_each_bad_field_alone_and_ignores_unknown_keys() {
        let schema = bolina();
        let stored = json!({
            "v": 1,
            "values": {
                "scheme": "dark",
                "palette": "dropped-palette",
                "post_list": "grid",
                "text_size": 9,
                "sidebar": "right",
                "logo": "file-id",
                "accent": "#00ff00",
            }
        });
        let (settings, issues) = ThemeSettings::read(&schema, &stored);
        assert_eq!(settings.scheme, Scheme::Dark, "a good field is kept");
        assert_eq!(
            settings.sidebar,
            Some(Sidebar::Right),
            "a good field is kept"
        );
        assert_eq!(settings.accent.as_deref(), Some("#00ff00"));
        assert_eq!(
            settings.palette.as_deref(),
            Some("bonaccia"),
            "a dropped palette is the default"
        );
        assert_eq!(settings.post_list, Some(PostList::Log), "the default list");
        assert_eq!(settings.text_size, TextSize::ONE);
        let fields: Vec<&str> = issues.iter().map(|i| i.field.as_str()).collect();
        for field in ["palette", "post_list", "text_size", "logo"] {
            assert!(fields.contains(&field), "{field} reported: {issues:?}");
        }
        assert_eq!(issues.len(), 4, "{issues:?}");

        // Not an envelope at all: the defaults, said once.
        let (settings, issues) = ThemeSettings::read(&schema, &json!("garbage"));
        assert_eq!(settings, schema.defaults);
        assert_eq!(issues.len(), 1);

        // A pair that no longer fits the budget is the default pair.
        let mut tight = schema.clone();
        tight.font_budget_kb = 100;
        tight.defaults.font_body = FontId::SystemSerif;
        let stored = json!({ "v": 1, "values": { "font_body": "literata", "scheme": "light" } });
        let (settings, issues) = ThemeSettings::read(&tight, &stored);
        assert_eq!(settings.font_body, FontId::SystemSerif);
        assert_eq!(settings.scheme, Scheme::Light, "the rest is kept");
        assert_eq!(issues.len(), 1, "{issues:?}");
    }

    #[test]
    fn a_message_is_logged_once() {
        let message = format!("bg27b once {}", uuid::Uuid::now_v7());
        assert!(first_time(&message));
        assert!(!first_time(&message));
    }

    #[test]
    fn manifests_refuse_more_than_three_values_and_defaults_outside_their_lists() {
        let four = ManifestSettings {
            options: ManifestOptions {
                post_list: Some(vec![
                    PostList::Log,
                    PostList::Cards,
                    PostList::Full,
                    PostList::Dense,
                ]),
                ..Default::default()
            },
            ..Default::default()
        };
        let e = four.apply(&ThemeSchema::default(), true).unwrap_err();
        assert!(e.contains("at most 3"), "{e}");

        let outside = ManifestSettings {
            options: ManifestOptions {
                post_list: Some(vec![PostList::Log]),
                ..Default::default()
            },
            defaults: SettingsInput {
                post_list: Some(PostList::Cards),
                ..Default::default()
            },
            ..Default::default()
        };
        let e = outside.apply(&ThemeSchema::default(), true).unwrap_err();
        assert!(e.starts_with("[defaults]"), "{e}");

        let not_listed = ManifestSettings {
            defaults: SettingsInput {
                header_style: Some(HeaderStyle::Plain),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(not_listed.apply(&ThemeSchema::default(), true).is_err());

        let budget = ManifestSettings {
            font_budget_kb: Some(180),
            ..Default::default()
        };
        assert!(
            budget.apply(&ThemeSchema::default(), true).is_err(),
            "no reason"
        );
        let budget = ManifestSettings {
            font_budget_kb: Some(300),
            font_budget_reason: "big".into(),
            ..Default::default()
        };
        assert!(
            budget.apply(&ThemeSchema::default(), true).is_err(),
            "over 250"
        );
    }

    #[test]
    fn a_child_narrows_options_adds_palettes_and_changes_defaults_but_adds_no_option() {
        let base = bolina();
        let child = ManifestSettings {
            options: ManifestOptions {
                sidebar: Some(vec![Sidebar::Right]),
                post_list: Some(vec![PostList::Cards, PostList::Full]),
                ..Default::default()
            },
            defaults: SettingsInput {
                palette: Some("masthead".into()),
                ..Default::default()
            },
            palettes: vec![Palette {
                id: "masthead".into(),
                name: "Masthead".into(),
                ..crate::theme::palette::tests::fixtures().remove(2)
            }],
            ..Default::default()
        };
        let schema = child.apply(&base, false).unwrap();
        assert_eq!(schema.options.sidebar, vec![Sidebar::Right]);
        assert_eq!(
            schema.options.header_style, base.options.header_style,
            "inherited"
        );
        assert_eq!(schema.palettes.len(), 3, "added to the base's");
        assert_eq!(schema.defaults.palette.as_deref(), Some("masthead"));
        assert_eq!(
            schema.defaults.post_list,
            Some(PostList::Cards),
            "the base's default log is narrowed away: the first offered"
        );
        assert_eq!(schema.defaults.sidebar, Some(Sidebar::Right));
        assert_eq!(schema.defaults.font_body, FontId::Literata, "inherited");
        assert_eq!(schema.font_budget_kb, 250, "inherited");

        let adds_value = ManifestSettings {
            options: ManifestOptions {
                post_list: Some(vec![PostList::Grid]),
                ..Default::default()
            },
            ..Default::default()
        };
        let e = adds_value.apply(&base, false).unwrap_err();
        assert!(e.contains("adds post_list grid"), "{e}");

        let mut plain = base.clone();
        plain.options.featured_images.clear();
        let adds_option = ManifestSettings {
            options: ManifestOptions {
                featured_images: Some(vec![FeaturedImages::On]),
                ..Default::default()
            },
            ..Default::default()
        };
        let e = adds_option.apply(&plain, false).unwrap_err();
        assert!(e.contains("adds the option featured_images"), "{e}");

        let adds_font = ManifestSettings {
            options: ManifestOptions {
                fonts: Some(vec![FontId::Fraunces]),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(adds_font.apply(&base, false).is_err());

        let reuses_palette = ManifestSettings {
            palettes: vec![Palette {
                id: "bonaccia".into(),
                name: "Again".into(),
                ..crate::theme::palette::tests::fixtures().remove(2)
            }],
            ..Default::default()
        };
        assert!(reuses_palette.apply(&base, false).is_err());
    }

    /// Own colours are stored as typed, lowercased `#rrggbb` values beside
    /// the chosen palette, which turning them off returns to; anything else,
    /// an extra key among it, or colours no lightness makes readable, is
    /// refused on write.
    #[test]
    fn own_colours_are_stored_typed_and_anything_else_is_refused() {
        let schema = bolina();
        let own = json!({ "page": "#FFF8E7", "text": "#2b2118", "accent": "#b5451b" });
        let chosen = ThemeSettings::validate(
            &schema,
            &json!({ "palette": "burrasca", "custom_palette": own }),
        )
        .unwrap();
        let want = CustomPalette {
            page: "#fff8e7".into(),
            text: "#2b2118".into(),
            accent: "#b5451b".into(),
        };
        assert_eq!(chosen.custom_palette.as_ref(), Some(&want));
        let (read, issues) = ThemeSettings::read(&schema, &chosen.to_stored());
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(read, chosen);
        let off = ThemeSettings::validate(
            &schema,
            &json!({ "palette": "burrasca", "custom_palette": "" }),
        )
        .unwrap();
        assert_eq!(
            (off.custom_palette, off.palette.as_deref()),
            (None, Some("burrasca"))
        );
        let stock =
            ThemeSettings::validate(&ThemeSchema::default(), &json!({ "custom_palette": own }))
                .unwrap();
        assert_eq!(stock.custom_palette.as_ref(), Some(&want));
        // Not a theme without palettes, whose own CSS draws fixed colours.
        let fixed = ThemeSchema {
            palettes: Vec::new(),
            ..ThemeSchema::default()
        };
        let e = ThemeSettings::validate(&fixed, &json!({ "custom_palette": own })).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("custom_palette"));
        assert!(
            ThemeSettings::validate(&ThemeSchema::default(), &json!({ "custom_palette": "" }))
                .is_ok()
        );
        // Nor a theme's default: a theme offers palettes by name.
        let defaults: SettingsInput =
            serde_json::from_value(json!({ "custom_palette": own })).unwrap();
        let manifest = ManifestSettings {
            defaults,
            ..Default::default()
        };
        assert!(manifest.check().unwrap_err().contains("custom_palette"));

        for bad in [
            json!("#fff8e7"),
            json!(1),
            json!(["#fff8e7", "#2b2118", "#b5451b"]),
            json!({ "page": "#fff8e7", "text": "#2b2118" }),
            json!({ "page": "#fff8e7", "text": "#2b2118", "accent": "#b5451b", "x": "#000000" }),
            json!({ "page": "red", "text": "#2b2118", "accent": "#b5451b" }),
            json!({ "page": "#fff8e7", "text": "#2b211", "accent": "#b5451b" }),
            json!({ "page": "#fff8e7", "text": "#2b2118", "accent": "#b5451g" }),
            json!({ "page": "#fff8e7;}", "text": "#2b2118", "accent": "#b5451b" }),
            json!({ "page": "#222222", "text": "#eeeeee", "accent": "#ffcc00" }),
        ] {
            let e =
                ThemeSettings::validate(&schema, &json!({ "custom_palette": bad })).unwrap_err();
            assert_eq!(e.field.as_deref(), Some("custom_palette"), "{bad}: {e}");
        }
    }

    #[test]
    fn the_palettes_own_accent_survives_a_store_and_read() {
        let mut schema = bolina();
        schema.defaults.accent = Some("#112233".into());
        let chosen = ThemeSettings::validate(&schema, &json!({ "accent": "" })).unwrap();
        assert_eq!(chosen.accent, None, "empty is the palette's own");
        let (read, issues) = ThemeSettings::read(&schema, &chosen.to_stored());
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(read.accent, None, "not the theme's default #112233");
        assert_eq!(read, chosen);
    }

    #[test]
    fn a_null_is_refused_on_write_and_reported_on_read() {
        let schema = bolina();
        let e = ThemeSettings::validate(&schema, &json!({ "scheme": "dark", "post_list": null }))
            .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("post_list"));
        assert!(e.message.contains("may not be null"), "{}", e.message);

        let (read, issues) = ThemeSettings::read(
            &schema,
            &json!({ "v": 1, "values": { "scheme": "dark", "post_list": null } }),
        );
        assert_eq!(read.scheme, Scheme::Dark);
        assert_eq!(read.post_list, schema.defaults.post_list);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].field, "post_list");
    }

    #[test]
    fn past_the_cap_new_messages_are_dropped_and_old_ones_stay_quiet() {
        let mut logged = Logged::default();
        assert!(logged.first_time("a", 2));
        assert!(logged.first_time("b", 2));
        assert!(!logged.first_time("a", 2), "a repeat");
        assert!(!logged.first_time("c", 2), "past the cap");
        assert!(logged.full);
        assert!(!logged.first_time("a", 2), "still remembered, not cleared");
        assert!(!logged.first_time("b", 2));
        assert_eq!(logged.seen.len(), 2);
    }

    #[test]
    fn body_classes_name_each_offered_structural_value_and_nothing_else() {
        let schema = bolina();
        let classes = |stored: Value| {
            ThemeSettings::read(&schema, &stored)
                .0
                .body_classes(&schema.options)
        };
        let cases: &[(Value, &[&str])] = &[
            (
                json!({ "v": 1, "values": {} }),
                &[
                    "theme-sidebar--none",
                    "theme-header--plain",
                    "theme-list--log",
                    "theme-images--on",
                ],
            ),
            (
                json!({ "v": 1, "values": { "sidebar": "right", "header_style": "photo", "post_list": "full", "featured_images": "off" } }),
                &[
                    "theme-sidebar--right",
                    "theme-header--photo",
                    "theme-list--full",
                    "theme-images--off",
                ],
            ),
            // Stored strings that are no value, or a value the theme does not
            // offer, read as the defaults: nothing stored reaches the class.
            (
                json!({ "v": 1, "values": { "sidebar": "\" onclick=\"x", "post_list": "titles", "header_style": "plain x" } }),
                &[
                    "theme-sidebar--none",
                    "theme-header--plain",
                    "theme-list--log",
                    "theme-images--on",
                ],
            ),
        ];
        for (stored, expected) in cases {
            assert_eq!(classes(stored.clone()), *expected, "{stored}");
        }

        // An option the theme does not declare gives no class, whatever the
        // settings hold.
        let mut settings = ThemeSettings::kernel_defaults();
        settings.sidebar = Some(Sidebar::Right);
        settings.post_list = Some(PostList::Titles);
        assert!(settings.body_classes(&ThemeOptions::default()).is_empty());
        let options = ThemeOptions {
            post_list: vec![PostList::Titles],
            ..ThemeOptions::default()
        };
        assert_eq!(settings.body_classes(&options), ["theme-list--titles"]);
    }

    #[test]
    fn an_owner_turns_off_a_sticky_bar_the_theme_turns_on() {
        let manifest = ManifestSettings {
            defaults: SettingsInput {
                sticky_bar: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let schema = manifest.apply(&ThemeSchema::default(), true).unwrap();
        assert!(schema.defaults.sticky_bar);
        let off = ThemeSettings {
            sticky_bar: false,
            ..schema.defaults.clone()
        };
        let stored = off.to_stored();
        assert_eq!(stored["values"]["sticky_bar"], json!(false));
        let (read, issues) = ThemeSettings::read(&schema, &stored);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(
            !read.sticky_bar,
            "the owner's off holds over the theme's on"
        );
        // Nothing stored at all is the theme's default.
        let (read, _) = ThemeSettings::read(&schema, &json!({ "values": {} }));
        assert!(read.sticky_bar);
    }
}
