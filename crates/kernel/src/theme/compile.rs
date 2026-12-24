//! The per site stylesheet compiler (themes parts (c) and (d),
//! `docs/design/themes.md`, "Compilation (part (c))" and "Light and dark
//! (part (d))").
//!
//! A site's validated [`ThemeSettings`] and its theme's resolved [`Palette`]
//! compile, on save, to a small sheet of custom properties served at
//! `/_theme/{sha256}.css`. Every value in it goes through a typed function
//! of this module, built from an enum or a number: [`TextSize::css`],
//! [`Measure::css`], [`Density::spacing`] with [`Spacing`]'s two numbers,
//! [`FontId::stack`] and [`Oklch::css`]. `format!` writes numbers and the
//! kernel's own token names only, and the only strings that reach the sheet
//! are the kernel's own `&'static str`. No stored string is ever
//! concatenated into the CSS: the output is a function of the typed values alone, which the injection
//! property test below proves against arbitrary JSON.
//!
//! A theme with palettes also gets its colours: the chosen palette's tokens
//! per mode, with the owner's accent adjusted to it, and on `:root` the
//! component properties `static/css/base.css` reads, as aliases of those
//! tokens. A theme without palettes compiles no colour at all, so its sheet
//! is the part (c) sheet.

use std::borrow::Cow;

use sha2::{Digest, Sha256};

use super::accent::{AdjustedAccent, OnAccent, adjust};
use super::colour::{Oklch, contrast};
use super::derive::derive;
use super::palette::{Mode, Palette, Tokens};
use super::settings::{
    Density, FontId, LineLength, Scheme, TextSize, ThemeSchema, ThemeSettings, first_time,
    over_web_families,
};
use super::webfont::{self, SYSTEM_MONO, SYSTEM_SANS, SYSTEM_SERIF};

/// The compiler's version, stored beside each hash (`theme_css.<machine
/// name>` = `{ "sha256", "compiler", "settings_rev" }`). Bump it whenever the
/// compiled output for the same settings changes, so a recompile may replace
/// a hash an older compiler stored, and an older binary never replaces a
/// newer one's (`choice::store_recompiled`).
pub const COMPILER: u32 = 5;

/// The number of rules a sheet with a palette holds: `:root` and three
/// scheme blocks, whichever scheme the owner chose. A sheet without one is
/// the `:root` rule alone.
pub const RULE_COUNT: usize = 4;

/// The scheme selectors and media queries. The selectors read the reader's
/// choice, which `static/js/scheme.js` sets as `data-scheme` on `<html>`.
const NOT_CHOSEN_LIGHT: &str = ":root:not([data-scheme=light])";
const CHOSEN_LIGHT: &str = ":root[data-scheme=light]";
const CHOSEN_DARK: &str = ":root[data-scheme=dark]";
const CHOSEN_DEVICE: &str = ":root[data-scheme=device]";
const DEVICE_LIGHT: &str = "@media (prefers-color-scheme: light)";
const DEVICE_DARK: &str = "@media (prefers-color-scheme: dark)";

/// Every string the compiler may put in a sheet that is not made of the
/// characters `[a-z0-9#%.,()\-:;{}\s]`: the font stacks, the `@font-face`
/// rules and the scheme selectors and media queries. The injection test
/// removes these and then checks every remaining character.
#[cfg(test)]
fn static_strings() -> Vec<&'static str> {
    // The web stacks first: each holds a system stack, which must not be
    // taken out of it first.
    let mut out = Vec::new();
    for family in &webfont::FAMILIES {
        out.push(family.stack);
        for face in std::iter::once(&family.roman).chain(&family.italic) {
            out.extend(face.rules);
        }
    }
    out.extend([
        SYSTEM_SANS,
        SYSTEM_SERIF,
        SYSTEM_MONO,
        NOT_CHOSEN_LIGHT,
        CHOSEN_LIGHT,
        CHOSEN_DARK,
        CHOSEN_DEVICE,
        DEVICE_LIGHT,
        DEVICE_DARK,
    ]);
    out
}

/// `hundredths / 100` written the shortest exact way: `1`, `1.05`, `1.6`,
/// `0.75`. Numbers only.
fn decimal(hundredths: u32) -> String {
    let (whole, frac) = (hundredths / 100, hundredths % 100);
    if frac == 0 {
        format!("{whole}")
    } else if frac % 10 == 0 {
        format!("{whole}.{}", frac / 10)
    } else {
        format!("{whole}.{frac:02}")
    }
}

impl TextSize {
    /// `--text-scale`: the multiplier on the reader's own default size.
    pub fn css(self) -> String {
        decimal(u32::from(self.hundredths()))
    }
}

/// The measure, a line length in `ch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measure {
    /// Characters per line.
    pub ch: u8,
}

impl Measure {
    /// `--measure`, such as `62ch`.
    pub fn css(self) -> String {
        format!("{}ch", self.ch)
    }
}

impl LineLength {
    /// The measure this line length sets: 45, 62 or 75 `ch`.
    pub fn measure(self) -> Measure {
        Measure {
            ch: match self {
                LineLength::Narrow => 45,
                LineLength::Medium => 62,
                LineLength::Wide => 75,
            },
        }
    }
}

/// What a density sets: the body line height and a multiplier on the block
/// gaps, both in hundredths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spacing {
    /// Body line height, never under 1.5.
    pub leading: u16,
    /// Multiplier on the block gaps.
    pub scale: u16,
}

impl Spacing {
    /// `--leading`.
    pub fn leading_css(self) -> String {
        decimal(u32::from(self.leading))
    }

    /// `--space-scale`.
    pub fn scale_css(self) -> String {
        decimal(u32::from(self.scale))
    }
}

impl Density {
    /// The density mapping (`docs/design/themes.md`, "Type and sizes"):
    /// `airy` 1.7 and 1.25, `regular` 1.6 and 1, `compact` 1.55 and 0.75.
    pub fn spacing(self) -> Spacing {
        let (leading, scale) = match self {
            Density::Airy => (170, 125),
            Density::Regular => (160, 100),
            Density::Compact => (155, 75),
        };
        Spacing { leading, scale }
    }
}

impl FontId {
    /// The font's stack: a web face's family, its fallback face and the
    /// system stack, or a system stack alone.
    pub fn stack(self) -> &'static str {
        match (webfont::family(self), self) {
            (Some(family), _) => family.stack,
            (None, FontId::SystemSerif) => SYSTEM_SERIF,
            (None, _) => SYSTEM_SANS,
        }
    }
}

impl Oklch {
    /// `oklch(L C H)`, each number written exactly, so a value at a
    /// contrast threshold stays on its side of it.
    pub fn css(self) -> String {
        format!("oklch({} {} {})", self.l, self.c, self.h)
    }
}

impl OnAccent {
    /// The token drawn on a fill.
    fn css(self) -> &'static str {
        match self {
            OnAccent::Text => "var(--text)",
            OnAccent::Page => "var(--page)",
        }
    }
}

/// One declaration: a property and its value.
type Declaration = (Cow<'static, str>, Cow<'static, str>);

fn declaration(name: &'static str, value: impl Into<Cow<'static, str>>) -> Declaration {
    (name.into(), value.into())
}

/// The component properties `static/css/base.css` reads, by the role each
/// plays there, as aliases of the palette tokens (`docs/design/themes.md`,
/// "Colour and contrast (part (d))"). Declared once on `:root`; the tokens
/// they read change with the scheme.
const COMPONENT_ALIASES: &[(&str, &str)] = &[
    ("--gray-900", "var(--text)"),
    ("--gray-800", "var(--text)"),
    ("--gray-700", "var(--text)"),
    ("--gray-600", "var(--text-muted)"),
    ("--gray-500", "var(--text-muted)"),
    ("--text-note", "var(--text-muted)"),
    ("--gray-400", "var(--text-faint)"),
    ("--text-fainter", "var(--text-faint)"),
    ("--danger", "var(--error)"),
    ("--ink-error", "var(--error)"),
    ("--success", "var(--ok)"),
    ("--ink-ok", "var(--ok)"),
    ("--warning", "var(--warn)"),
    ("--ink-warn", "var(--warn)"),
    ("--gray-50", "var(--page)"),
    ("--gray-100", "var(--surface)"),
    ("--white", "var(--surface)"),
    ("--gray-200", "var(--border)"),
    ("--gray-300", "var(--border)"),
    ("--rule", "var(--border)"),
    ("--rule-strong", "var(--border)"),
    ("--control-border", "var(--text-faint)"),
    ("--primary", "var(--accent)"),
    ("--primary-dark", "var(--accent)"),
    ("--primary-darker", "var(--accent)"),
    ("--focus-ring", "var(--accent)"),
    ("--skip-link", "var(--accent)"),
    // The hero lens draws white text on a black scrim over its image, so
    // its fill stays dark in both modes.
    ("--hero-fill", "oklch(0.21 0.03 265)"),
    // The adjusted accent is only just 4.5:1 on the surfaces, so any of it
    // mixed into the fill behind accent text would take it under.
    ("--primary-50", "var(--page)"),
    // Read only by `base.css`'s default `--focus-ring`, which this sheet sets.
    (
        "--primary-light",
        "color-mix(in oklab, var(--accent) 15%, var(--surface))",
    ),
    ("--on-primary", "var(--on-accent)"),
    (
        "--gradient-primary",
        "linear-gradient(var(--primary), var(--primary))",
    ),
    (
        "--gradient-hero",
        "linear-gradient(var(--surface-header), var(--surface-header))",
    ),
    ("--on-hero", "var(--text)"),
    ("--on-hero-muted", "var(--text-muted)"),
    (
        "--button-secondary",
        "color-mix(in oklab, var(--text) 8%, var(--surface))",
    ),
    (
        "--button-secondary-hover",
        "color-mix(in oklab, var(--text) 14%, var(--surface))",
    ),
    (
        "--notice-error-bg",
        "color-mix(in oklab, var(--error) 10%, var(--surface))",
    ),
    ("--notice-error-border", "var(--error)"),
    (
        "--notice-ok-bg",
        "color-mix(in oklab, var(--ok) 10%, var(--surface))",
    ),
    ("--notice-ok-border", "var(--ok)"),
    (
        "--notice-warn-bg",
        "color-mix(in oklab, var(--warn) 10%, var(--surface))",
    ),
    ("--notice-warn-border", "var(--warn)"),
    (
        "--message-error-bg",
        "color-mix(in oklab, var(--error) 10%, var(--surface))",
    ),
    ("--message-error-border", "var(--error)"),
    (
        "--message-ok-bg",
        "color-mix(in oklab, var(--ok) 10%, var(--surface))",
    ),
    ("--message-ok-border", "var(--ok)"),
    (
        "--message-warn-bg",
        "color-mix(in oklab, var(--warn) 10%, var(--surface))",
    ),
    ("--message-warn-border", "var(--warn)"),
    // Code keywords in the accent, which reaches 4.5:1 on every surface.
    ("--code-keyword", "var(--accent)"),
    // Not a colour: a hovered primary button would fade over the page,
    // taking its label under 4.5:1; its lift and glow still mark the hover.
    ("--button-hover-opacity", "1"),
];

/// What a palette sheet is compiled from besides the settings: the palette
/// the settings chose and the owner's accent adjusted to it in each mode.
/// The adjustment is most of the cost of a compile, so the theme map works
/// it out once per site (`SiteTheme::palette`) and every compile of that
/// site's sheet reuses it. The code colours' lightness and chroma, a search
/// of their own, are found once here too, so a rebuild that reuses the
/// value repeats neither.
#[derive(Debug, Clone, PartialEq)]
pub struct SheetPalette {
    pub palette: Palette,
    pub accent: AdjustedAccent,
    /// `--code-l` and `--code-c` in light and in dark mode.
    code: [(f64, f64); 2],
}

impl SheetPalette {
    /// The owner's own palette when `settings` hold one that derives, or
    /// else the palette they chose in `schema`, with their accent adjusted
    /// to it; `None` for neither. Own colours that no longer derive (a
    /// kernel release tightened a rule) fall back to the chosen palette,
    /// logged once.
    pub fn new(schema: &ThemeSchema, settings: &ThemeSettings) -> Option<Self> {
        let own = settings.custom_palette.as_ref().and_then(|own| {
            derive(own)
                .map_err(|e| {
                    let message = format!("stored own colours {own:?} no longer derive ({e})");
                    if first_time(&message) {
                        tracing::warn!("{message}; the theme's palette is used");
                    }
                })
                .ok()
        });
        let palette = match own {
            Some(derived) => derived.palette,
            None => schema.palette(settings)?.clone(),
        };
        let accent = adjust(&palette, settings.accent.as_deref());
        Some(Self::of(palette, accent))
    }

    /// `palette` with `accent`, its code colours found for both modes.
    fn of(palette: Palette, accent: AdjustedAccent) -> Self {
        // The search reads only the surfaces and the text, which the
        // adjusted accent leaves as the palette has them.
        let code = [Mode::Light, Mode::Dark].map(|m| palette.tokens(m).code_lightness_chroma());
        Self {
            palette,
            accent,
            code,
        }
    }

    fn code(&self, mode: Mode) -> (f64, f64) {
        match mode {
            Mode::Light => self.code[0],
            Mode::Dark => self.code[1],
        }
    }
}

/// One mode's colours: the palette's tokens with the adjusted accent, and
/// what is drawn on the accent and on `--error`.
struct ModeColours {
    tokens: Tokens,
    /// `--code-l` and `--code-c`, as [`SheetPalette`] found them.
    code: (f64, f64),
    on_accent: OnAccent,
    on_danger: OnAccent,
}

impl ModeColours {
    fn new(sheet: &SheetPalette, mode: Mode) -> Self {
        let adjusted = sheet.accent.mode(mode);
        let tokens = Tokens {
            accent: adjusted.accent,
            ..sheet.palette.tokens(mode).clone()
        };
        let on_error = |c: Oklch| contrast(c.to_linear(), tokens.error.to_linear());
        let on_danger = if on_error(tokens.text) >= on_error(tokens.page) {
            OnAccent::Text
        } else {
            OnAccent::Page
        };
        Self {
            code: sheet.code(mode),
            tokens,
            on_accent: adjusted.on_accent,
            on_danger,
        }
    }

    /// The tokens and the derived values, each concrete for the mode.
    fn declarations(&self) -> Vec<Declaration> {
        let mut out: Vec<Declaration> = self
            .tokens
            .named()
            .into_iter()
            .map(|(name, colour)| (format!("--{name}").into(), colour.css().into()))
            .collect();
        let (l, c) = self.code;
        out.push(declaration("--code-l", l.to_string()));
        out.push(declaration("--code-c", c.to_string()));
        out.push(declaration("--on-accent", self.on_accent.css()));
        out.push(declaration("--on-danger", self.on_danger.css()));
        out
    }
}

/// The sheet's colours: the owner's scheme and each mode's colours.
struct Colours {
    scheme: Scheme,
    light: ModeColours,
    dark: ModeColours,
}

impl Colours {
    fn new(settings: &ThemeSettings, sheet: &SheetPalette) -> Self {
        Self {
            scheme: settings.scheme,
            light: ModeColours::new(sheet, Mode::Light),
            dark: ModeColours::new(sheet, Mode::Dark),
        }
    }

    /// `--code-comment`, declared once: the share of `--text` that reads
    /// in both modes, since `--text` and `--page` change with the mode.
    fn code_comment(&self) -> Declaration {
        let percent = self
            .light
            .tokens
            .comment_percent()
            .max(self.dark.tokens.comment_percent());
        declaration(
            "--code-comment",
            format!("color-mix(in oklab, var(--text) {percent}%, var(--page))"),
        )
    }

    fn mode(&self, mode: Mode) -> &ModeColours {
        match mode {
            Mode::Light => &self.light,
            Mode::Dark => &self.dark,
        }
    }

    /// The owner's fixed mode, `None` when the site follows the device.
    fn fixed(&self) -> Option<Mode> {
        match self.scheme {
            Scheme::Device => None,
            Scheme::Light => Some(Mode::Light),
            Scheme::Dark => Some(Mode::Dark),
        }
    }
}

/// `color-scheme` set to `mode`, then `mode`'s colours.
fn scheme_declarations(colours: &Colours, mode: Mode) -> Vec<Declaration> {
    let mut out = vec![declaration("color-scheme", mode.as_str())];
    out.extend(colours.mode(mode).declarations());
    out
}

/// The `:root` declarations: every compiled setting, each from its typed
/// function, and with a palette the scheme `:root` shows, its colours and
/// the component aliases.
fn root_declarations(
    settings: &ThemeSettings,
    colours: Option<&Colours>,
    code: Option<FontId>,
) -> Vec<Declaration> {
    let spacing = settings.density.spacing();
    let mut out = vec![
        declaration("--text-scale", settings.text_size.css()),
        declaration("--measure", settings.line_length.measure().css()),
        declaration("--leading", spacing.leading_css()),
        declaration("--space-scale", spacing.scale_css()),
        declaration("--font-heading", settings.font_heading.stack()),
        declaration("--font-body", settings.font_body.stack()),
        declaration("--font-code", code.map_or(SYSTEM_MONO, FontId::stack)),
    ];
    if let Some(colours) = colours {
        match colours.fixed() {
            Some(mode) => out.extend(scheme_declarations(colours, mode)),
            None => {
                out.push(declaration("color-scheme", "light dark"));
                out.extend(colours.light.declarations());
            }
        }
        out.extend(
            COMPONENT_ALIASES
                .iter()
                .map(|(name, value)| declaration(name, *value)),
        );
        out.push(colours.code_comment());
    }
    out
}

/// A rule after `:root`: its media query, if any, its selector and its
/// declarations.
type SchemeBlock = (Option<&'static str>, &'static str, Vec<Declaration>);

/// The scheme blocks (`docs/design/themes.md`, "Light and dark (part
/// (d))"). Following the device, `:root` holds light, and dark applies under
/// a dark device unless the reader chose light, or wherever the reader chose
/// dark. A fixed scheme holds its mode on `:root`, the other only where the
/// reader chose it, and both again for a reader who chose "Device", so that
/// choice follows the device whatever the owner fixed.
fn scheme_blocks(colours: Option<&Colours>) -> Vec<SchemeBlock> {
    let Some(colours) = colours else {
        return Vec::new();
    };
    match colours.fixed() {
        None => vec![
            (
                Some(DEVICE_DARK),
                NOT_CHOSEN_LIGHT,
                scheme_declarations(colours, Mode::Dark),
            ),
            (None, CHOSEN_DARK, scheme_declarations(colours, Mode::Dark)),
            // The light tokens are already on `:root`, whose `light dark`
            // the device would otherwise resolve for form controls.
            (
                None,
                CHOSEN_LIGHT,
                vec![declaration("color-scheme", Mode::Light.as_str())],
            ),
        ],
        Some(fixed) => {
            let (other, chosen_other) = match fixed {
                Mode::Light => (Mode::Dark, CHOSEN_DARK),
                Mode::Dark => (Mode::Light, CHOSEN_LIGHT),
            };
            vec![
                (None, chosen_other, scheme_declarations(colours, other)),
                (
                    Some(DEVICE_LIGHT),
                    CHOSEN_DEVICE,
                    scheme_declarations(colours, Mode::Light),
                ),
                (
                    Some(DEVICE_DARK),
                    CHOSEN_DEVICE,
                    scheme_declarations(colours, Mode::Dark),
                ),
            ]
        }
    }
}

fn write_rule(css: &mut String, indent: &str, selector: &str, declarations: &[Declaration]) {
    css.push_str(indent);
    css.push_str(selector);
    css.push_str(" {\n");
    for (name, value) in declarations {
        css.push_str(indent);
        css.push_str("    ");
        css.push_str(name);
        css.push_str(": ");
        css.push_str(value);
        css.push_str(";\n");
    }
    css.push_str(indent);
    css.push_str("}\n");
}

/// Compile `settings` to the site's stylesheet, with `palette` their
/// [`SheetPalette`] (`None` for a theme without palettes). A pure function
/// of the typed values: the same input always gives the same bytes.
pub fn compile(
    settings: &ThemeSettings,
    palette: Option<&SheetPalette>,
    code: Option<FontId>,
) -> String {
    let colours = palette.map(|palette| Colours::new(settings, palette));
    // The theme's web monospace loads only where the owner's fonts leave
    // it, and the page then loads at most two web families.
    let code = code.filter(|code| {
        !settings.system_code_font
            && !over_web_families(settings.font_heading, settings.font_body, *code)
    });
    let mut css = String::with_capacity(if colours.is_some() { 6144 } else { 512 });
    for rule in webfont::rules(settings.font_heading, settings.font_body, code) {
        css.push_str(rule);
    }
    write_rule(
        &mut css,
        "",
        ":root",
        &root_declarations(settings, colours.as_ref(), code),
    );
    for (media, selector, declarations) in scheme_blocks(colours.as_ref()) {
        match media {
            Some(media) => {
                css.push_str(media);
                css.push_str(" {\n");
                write_rule(&mut css, "    ", selector, &declarations);
                css.push_str("}\n");
            }
            None => write_rule(&mut css, "", selector, &declarations),
        }
    }
    css
}

/// The SHA-256 of `css`, 64 lowercase hex characters: the sheet's name.
pub fn sheet_hash(css: &str) -> String {
    hex::encode(Sha256::digest(css.as_bytes()))
}

/// The hash in a `/_theme/` file name, when the name is exactly
/// `^[0-9a-f]{64}\.css$`.
pub fn hash_of_file_name(name: &str) -> Option<&str> {
    let hash = name.strip_suffix(".css")?;
    is_sheet_hash(hash).then_some(hash)
}

/// Whether `value` is a stored hash: 64 lowercase hex characters.
pub fn is_sheet_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::super::settings::{
        CustomPalette, FeaturedImages, HeaderStyle, ManifestOptions, ManifestSettings, PostList,
        SettingsInput, Sidebar, ThemeSchema,
    };
    use super::*;
    use crate::theme::accent::tests::hue_wheel;
    use crate::theme::colour::{Oklab, linear_from_srgb, srgb_from_linear};
    use crate::theme::palette::tests::{fixtures, repository_palettes};
    use crate::theme::palette::{BUTTON_SECONDARY, BUTTON_SECONDARY_HOVER, STATE_FILL, SURFACES};
    use proptest::prelude::*;
    use serde_json::{Value, json};
    use std::collections::HashMap;

    /// A theme offering every option, two palettes and every font, so most
    /// generated settings can validate.
    fn rich() -> ThemeSchema {
        ManifestSettings {
            options: ManifestOptions {
                sidebar: Some(vec![Sidebar::None, Sidebar::Right]),
                fonts: Some(vec![
                    FontId::Literata,
                    FontId::SourceSerif4,
                    FontId::PublicSans,
                ]),
                header_style: Some(vec![HeaderStyle::Plain, HeaderStyle::Photo]),
                post_list: Some(vec![PostList::Log, PostList::Cards, PostList::Full]),
                featured_images: Some(vec![FeaturedImages::On, FeaturedImages::Off]),
            },
            defaults: SettingsInput {
                palette: Some("bonaccia".into()),
                ..Default::default()
            },
            palettes: fixtures()[..2].to_vec(),
            font_budget_kb: Some(250),
            font_budget_reason: "a test".into(),
            font_code: None,
            ..Default::default()
        }
        .apply(&ThemeSchema::default(), true)
        .unwrap()
    }

    /// Every combination of the compiled settings.
    fn every_compiled_combination() -> Vec<ThemeSettings> {
        let mut out = Vec::new();
        for step in TextSize::STEPS {
            let size = TextSize::from_f64(f64::from(step) / 100.0).unwrap();
            for line in LineLength::ALL {
                for density in Density::ALL {
                    for heading in FontId::ALL {
                        for body in FontId::ALL {
                            out.push(ThemeSettings {
                                text_size: size,
                                line_length: *line,
                                density: *density,
                                font_heading: *heading,
                                font_body: *body,
                                ..ThemeSettings::kernel_defaults()
                            });
                        }
                    }
                }
            }
        }
        out
    }

    /// The characters a sheet may hold once the kernel's static strings are
    /// taken out: `[a-z0-9#%.,()\-:;{}\s]`. Part (d) adds none: OKLCH and
    /// `color-mix()` are written in these, and the scheme selectors and
    /// media queries, which need `[`, `]`, `=` and `@`, are static strings.
    fn allowed(c: char) -> bool {
        c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || "#%.,()-:;{}".contains(c)
            || c.is_whitespace()
    }

    /// One rule of a compiled sheet.
    struct Rule {
        /// The device scheme its `@media` asks for, if it has one.
        media: Option<Mode>,
        selector: &'static str,
        declarations: Vec<(String, String)>,
    }

    /// Every selector the compiler writes, with whether it matches `<html>`
    /// carrying `data-scheme` `chosen`, and its specificity.
    fn selector(selector: &str, chosen: Option<&str>) -> Option<(&'static str, bool, u8)> {
        [
            (":root", true, 1),
            (NOT_CHOSEN_LIGHT, chosen != Some("light"), 2),
            (CHOSEN_LIGHT, chosen == Some("light"), 2),
            (CHOSEN_DARK, chosen == Some("dark"), 2),
            (CHOSEN_DEVICE, chosen == Some("device"), 2),
        ]
        .into_iter()
        .find(|(s, _, _)| *s == selector)
    }

    /// The sheet's rules, refusing anything but the shape the compiler
    /// writes: rules of known selectors, optionally in a known `@media`,
    /// holding `name: value;` declarations.
    fn parse(css: &str) -> Vec<Rule> {
        let mut css = css.to_string();
        for family in &webfont::FAMILIES {
            for face in std::iter::once(&family.roman).chain(&family.italic) {
                for rule in face.rules {
                    css = css.replace(rule, "");
                }
            }
        }
        let css = css.as_str();
        let mut rules = Vec::new();
        let (mut media, mut open) = (None, None::<Rule>);
        for line in css.lines().map(str::trim) {
            if line == "}" {
                match open.take() {
                    Some(rule) => rules.push(rule),
                    None => assert!(media.take().is_some(), "unbalanced:\n{css}"),
                }
            } else if let Some(head) = line.strip_suffix(" {") {
                assert!(open.is_none(), "nested rule: {head}");
                let device = [(DEVICE_LIGHT, Mode::Light), (DEVICE_DARK, Mode::Dark)]
                    .into_iter()
                    .find(|(query, _)| *query == head);
                match device {
                    Some((_, mode)) => {
                        assert!(media.is_none(), "nested media: {head}");
                        media = Some(mode);
                    }
                    None => {
                        let (selector, _, _) = selector(head, None)
                            .unwrap_or_else(|| panic!("unknown selector {head:?}"));
                        open = Some(Rule {
                            media,
                            selector,
                            declarations: Vec::new(),
                        });
                    }
                }
            } else {
                let (name, value) = line
                    .strip_suffix(';')
                    .and_then(|l| l.split_once(": "))
                    .unwrap_or_else(|| panic!("not a declaration: {line:?}"));
                assert!(
                    name == "color-scheme"
                        || name.strip_prefix("--").is_some_and(|n| n
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
                    "{name}"
                );
                assert!(!value.contains([';', '{', '}']), "{value}");
                open.as_mut()
                    .unwrap_or_else(|| panic!("declaration outside a rule: {line}"))
                    .declarations
                    .push((name.to_string(), value.to_string()));
            }
        }
        assert!(open.is_none() && media.is_none(), "unclosed:\n{css}");
        rules
    }

    /// The sheet is the expected shape ([`parse`]), with `rules` rules and
    /// nothing outside `allowed` but the kernel's static strings.
    fn check_sheet(css: &str, rules: usize) {
        let mut rest = css.to_string();
        for s in static_strings() {
            rest = rest.replace(s, "");
        }
        if let Some(bad) = rest.chars().find(|c| !allowed(*c)) {
            panic!("character {bad:?} outside the allowed set in:\n{css}");
        }
        assert_eq!(parse(css).len(), rules, "{css}");
    }

    /// The custom properties `<html>` ends up with under the sheet, with
    /// the reader's `chosen` scheme and the device's: the rules that apply,
    /// in order of specificity and then of appearance, the cascade's order
    /// for these selectors.
    fn resolve(css: &str, chosen: Option<&str>, device: Mode) -> HashMap<String, String> {
        let mut applying: Vec<(u8, Rule)> = parse(css)
            .into_iter()
            .filter(|rule| rule.media.is_none_or(|m| m == device))
            .filter_map(|rule| {
                let (_, matches, specificity) = selector(rule.selector, chosen)?;
                matches.then_some((specificity, rule))
            })
            .collect();
        applying.sort_by_key(|(specificity, _)| *specificity);
        applying
            .into_iter()
            .flat_map(|(_, rule)| rule.declarations)
            .collect()
    }

    /// The colour a value computes to, through `var()`, `color-mix(in
    /// oklab, …)` and a solid `linear-gradient()`, reading only `props`: a
    /// property the sheet does not set panics.
    fn colour(props: &HashMap<String, String>, value: &str) -> Oklab {
        fn inner<'a>(value: &'a str, function: &str) -> Option<&'a str> {
            value.strip_prefix(function)?.strip_suffix(')')
        }
        fn eval(props: &HashMap<String, String>, value: &str, depth: u8) -> Oklab {
            assert!(depth < 8, "a cycle through {value}");
            if let Some(name) = inner(value, "var(") {
                let value = props
                    .get(name)
                    .unwrap_or_else(|| panic!("{name} is not set"));
                return eval(props, value, depth + 1);
            }
            if let Some(stops) = inner(value, "linear-gradient(") {
                let (a, b) = stops.split_once(", ").unwrap();
                assert_eq!(a, b, "a solid gradient");
                return eval(props, a, depth + 1);
            }
            if let Some(mix) = inner(value, "color-mix(in oklab, ") {
                let (a, b) = mix.split_once(", ").unwrap();
                let (a, share) = a.rsplit_once(' ').unwrap();
                let p = share.strip_suffix('%').unwrap().parse::<f64>().unwrap() / 100.0;
                return eval(props, a, depth + 1).mix(eval(props, b, depth + 1), p);
            }
            if let Some((before, rest)) = value
                .split_once("var(")
                .filter(|_| value.starts_with("oklch("))
            {
                let (name, after) = rest.split_once(')').unwrap();
                return eval(props, &format!("{before}{}{after}", props[name]), depth + 1);
            }
            if let Some(hex) = value.strip_prefix('#') {
                let rgb = u32::from_str_radix(hex, 16).unwrap();
                return Oklab::from_linear(
                    [16, 8, 0]
                        .map(|shift| linear_from_srgb(f64::from((rgb >> shift) & 0xff) / 255.0)),
                );
            }
            // Every digit, as a browser reads the sheet: `Oklch::parse` keeps
            // four places, which would move an adjusted accent the sheet
            // writes exactly at its threshold to the wrong side of it.
            let numbers: Vec<f64> = inner(value, "oklch(")
                .unwrap_or_else(|| panic!("{value} is not a colour"))
                .split_whitespace()
                .map(|n| n.parse().unwrap())
                .collect();
            let [l, c, h] = numbers[..] else {
                panic!("{value} is not a colour");
            };
            Oklch { l, c, h }.to_oklab()
        }
        eval(props, value, 0)
    }

    /// WCAG contrast of two properties as `props` computes them, clipped to
    /// sRGB as a display shows them.
    fn contrast_of(props: &HashMap<String, String>, fg: &str, bg: &str) -> f64 {
        let rgb = |name: &str| colour(props, &format!("var({name})")).to_display();
        contrast(rgb(fg), rgb(bg))
    }

    /// `palette` with the accent of `settings` adjusted to it.
    fn sheet_palette(palette: &Palette, settings: &ThemeSettings) -> SheetPalette {
        SheetPalette::of(palette.clone(), adjust(palette, settings.accent.as_deref()))
    }

    /// The sheet of `palette` with the owner's `scheme` and `accent`.
    fn palette_sheet(palette: &Palette, scheme: Scheme, accent: Option<&str>) -> String {
        let settings = ThemeSettings {
            scheme,
            palette: Some(palette.id.clone()),
            accent: accent.map(str::to_string),
            ..ThemeSettings::kernel_defaults()
        };
        compile(&settings, Some(&sheet_palette(palette, &settings)), None)
    }

    /// The mode the reader sees: the reader's choice, else the owner's fixed
    /// scheme, else the device; "Device" is the device whatever the owner
    /// fixed.
    fn expected_mode(owner: Scheme, chosen: Option<&str>, device: Mode) -> Mode {
        match (chosen, owner) {
            (Some("light"), _) | (None, Scheme::Light) => Mode::Light,
            (Some("dark"), _) | (None, Scheme::Dark) => Mode::Dark,
            _ => device,
        }
    }

    /// `color-scheme` as the browser uses it: `light dark` is the device's.
    fn used_scheme(value: &str, device: Mode) -> &str {
        if value == "light dark" {
            device.as_str()
        } else {
            value
        }
    }

    /// Every custom property `static/css/base.css` reads with `var()` that
    /// is a colour: all but the shape, motion and spacing ones, which keep
    /// `base.css`'s defaults.
    fn base_css_colours() -> Vec<String> {
        let base_css = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/css/base.css"),
        )
        .unwrap();
        let mut names: Vec<String> = base_css
            .split("var(")
            .skip(1)
            .map(|rest| {
                rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .next()
                    .unwrap()
                    .to_string()
            })
            .filter(|name| {
                ![
                    "--radius",
                    "--shadow",
                    "--transition",
                    "--gap-",
                    "--layout-gap",
                    "--sidebar-width",
                    "--space-scale",
                    "--button-hover-opacity",
                    // `base.css` draws the rest of the code roles from what
                    // the sheet sets; `every_code_token_reaches_4_5_to_1_on_its_ground`
                    // holds every role to its contrast.
                    "--code-",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            })
            .collect();
        names.sort();
        names.dedup();
        assert!(names.len() > 40, "{names:?}");
        names
    }

    /// Every foreground and background pair `static/css/base.css` draws, by
    /// the properties it draws them with, and the contrast each needs.
    fn pairs() -> Vec<(&'static str, &'static str, f64)> {
        const TEXT: f64 = 4.5;
        const UI: f64 = 3.0;
        // Text on the page, and on cards, tables, chips and the lightbox.
        let text = [
            "--gray-900",
            "--gray-800",
            "--gray-700",
            "--gray-600",
            "--gray-500",
            "--gray-400",
            "--text-muted",
            "--text-note",
            "--text-faint",
            "--text-fainter",
            "--primary",
            "--primary-dark",
            "--ink-ok",
            "--ink-error",
            "--ink-warn",
        ];
        let grounds = ["--gray-50", "--surface", "--gray-100", "--white"];
        let mut out: Vec<_> = text
            .iter()
            .flat_map(|fg| grounds.iter().map(move |bg| (*fg, *bg, TEXT)))
            .collect();
        // Text on a fill of its own.
        out.extend(
            [
                ("--gray-900", "--notice-error-bg"),
                ("--gray-900", "--notice-ok-bg"),
                ("--gray-900", "--notice-warn-bg"),
                ("--ink-error", "--message-error-bg"),
                ("--ink-ok", "--message-ok-bg"),
                ("--warning", "--message-warn-bg"),
                ("--on-primary", "--primary-dark"),
                ("--on-primary", "--gradient-primary"),
                ("--on-primary", "--primary-darker"),
                ("--on-primary", "--skip-link"),
                ("--on-danger", "--danger"),
                ("--gray-700", "--button-secondary"),
                ("--gray-700", "--button-secondary-hover"),
                ("--gray-600", "--button-secondary"),
                ("--primary", "--primary-50"),
                ("--on-hero", "--gradient-hero"),
                ("--on-hero-muted", "--gradient-hero"),
            ]
            .map(|(fg, bg)| (fg, bg, TEXT)),
        );
        // The focus ring, the input focus ring and control borders against
        // the page, cards and the input fills (the page or a card).
        for ring in ["--primary", "--focus-ring", "--control-border"] {
            out.extend(["--gray-50", "--surface"].map(|bg| (ring, bg, UI)));
        }
        out.extend(
            [
                "--notice-error-border",
                "--notice-ok-border",
                "--notice-warn-border",
                "--message-error-border",
                "--message-ok-border",
                "--message-warn-border",
            ]
            .map(|border| (border, "--surface", UI)),
        );
        out
    }

    /// The owner's colour as entered, and none: the palette's own.
    fn accents() -> Vec<Option<String>> {
        std::iter::once(None)
            .chain(hue_wheel().into_iter().map(Some))
            .collect()
    }

    #[test]
    fn the_typed_values_are_the_designs() {
        let size = |v| TextSize::from_f64(v).unwrap().css();
        assert_eq!(
            [1.0, 1.05, 1.10, 1.15, 1.20, 1.25].map(size),
            ["1", "1.05", "1.1", "1.15", "1.2", "1.25"]
        );
        assert_eq!(LineLength::Narrow.measure().css(), "45ch");
        assert_eq!(LineLength::Medium.measure().css(), "62ch");
        assert_eq!(LineLength::Wide.measure().css(), "75ch");
        let spacing = |d: Density| (d.spacing().leading_css(), d.spacing().scale_css());
        assert_eq!(spacing(Density::Airy), ("1.7".into(), "1.25".into()));
        assert_eq!(spacing(Density::Regular), ("1.6".into(), "1".into()));
        assert_eq!(spacing(Density::Compact), ("1.55".into(), "0.75".into()));
        for density in Density::ALL {
            assert!(density.spacing().leading >= 150, "never under 1.5");
        }
        assert_eq!(FontId::SystemSans.stack(), SYSTEM_SANS);
        assert_eq!(FontId::SystemSerif.stack(), SYSTEM_SERIF);
        for (font, stack) in [
            (FontId::Literata, SYSTEM_SERIF),
            (FontId::AtkinsonHyperlegibleNext, SYSTEM_SANS),
            (FontId::JetbrainsMono, SYSTEM_MONO),
        ] {
            let name = webfont::family(font).unwrap().name;
            assert_eq!(
                font.stack(),
                format!("\"{name}\", \"{name} Fallback\", {stack}")
            );
        }
        for font in FontId::ALL {
            assert!(static_strings().contains(&font.stack()), "{font:?}");
        }
        let colour = Oklch {
            l: 0.4731,
            c: 0.1,
            h: 235.0,
        };
        assert_eq!(colour.css(), "oklch(0.4731 0.1 235)");
        assert_eq!(Oklch::parse(&colour.css()), Some(colour));
    }

    /// Every valid combination compiles to a sheet of the expected shape, in
    /// under 5 ms and at most 8 KB raw: without a palette every compiled
    /// setting, and with one every palette, scheme and accent with the
    /// longest font stacks.
    #[test]
    fn every_valid_setting_compiles_small_and_fast() {
        let mut cases: Vec<(ThemeSettings, Option<SheetPalette>)> = every_compiled_combination()
            .into_iter()
            .map(|settings| (settings, None))
            .collect();
        for palette in repository_palettes() {
            for scheme in Scheme::ALL {
                for accent in accents() {
                    let settings = ThemeSettings {
                        scheme: *scheme,
                        palette: Some(palette.id.clone()),
                        accent,
                        font_heading: FontId::SystemSans,
                        font_body: FontId::SystemSans,
                        ..ThemeSettings::kernel_defaults()
                    };
                    let palette = sheet_palette(&palette, &settings);
                    cases.push((settings, Some(palette)));
                }
            }
        }
        // The longest any palette writes: every token at the places
        // `Oklch::parse` keeps, and the adjusted accent at full precision.
        let long = Oklch {
            l: 0.1234,
            c: 0.1234,
            h: 123.1234,
        };
        let longest = Tokens {
            page: long,
            surface: long,
            surface_quote: long,
            surface_code: long,
            surface_header: long,
            text: long,
            text_muted: long,
            text_faint: long,
            border: long,
            accent: long,
            ok: long,
            warn: long,
            error: long,
            diff_add: long,
            diff_del: long,
        };
        let unrounded = Oklch {
            l: 1.0 / 7.0,
            c: 1.0 / 7.0,
            h: 1000.0 / 7.0,
        };
        let longest_from = cases.len();
        for scheme in Scheme::ALL {
            let base = &repository_palettes()[0];
            let settings = ThemeSettings {
                scheme: *scheme,
                palette: Some(base.id.clone()),
                ..ThemeSettings::kernel_defaults()
            };
            let mut palette = sheet_palette(base, &settings);
            palette.palette.light = longest.clone();
            palette.palette.dark = longest.clone();
            palette.accent.light.accent = unrounded;
            palette.accent.dark.accent = unrounded;
            cases.push((settings, Some(palette)));
        }
        // The longest palette cases again with every font pair and with and without
        // the theme's web monospace: up to four web files (a heading roman,
        // a body roman and italic, a code roman) is the most a sheet loads.
        let with_fonts: Vec<_> = cases
            .iter()
            .skip(longest_from)
            .flat_map(|(settings, palette)| {
                let mut out = Vec::new();
                for font_heading in FontId::ALL {
                    for font_body in FontId::ALL {
                        for code in [None, Some(FontId::JetbrainsMono)] {
                            let settings = ThemeSettings {
                                font_heading: *font_heading,
                                font_body: *font_body,
                                ..settings.clone()
                            };
                            out.push((settings, palette.clone(), code));
                        }
                    }
                }
                out
            })
            .collect();
        let cases: Vec<_> = cases
            .into_iter()
            .map(|(settings, palette)| (settings, palette, None))
            .chain(with_fonts)
            .collect();
        let mut slowest = std::time::Duration::ZERO;
        let mut largest = 0;
        for (settings, palette, code) in &cases {
            // The fastest of three runs: a compile's own time, not a pause
            // of the test thread that happened to fall inside one run.
            let mut fastest = std::time::Duration::MAX;
            let mut css = String::new();
            for _ in 0..3 {
                let start = std::time::Instant::now();
                css = compile(settings, palette.as_ref(), *code);
                fastest = fastest.min(start.elapsed());
            }
            slowest = slowest.max(fastest);
            largest = largest.max(css.len());
            check_sheet(&css, if palette.is_some() { RULE_COUNT } else { 1 });
        }
        assert!(
            slowest < std::time::Duration::from_millis(5),
            "slowest compile {slowest:?}"
        );
        assert!(largest <= 8 * 1024, "largest sheet {largest} bytes");
        let adjusting = repository_palettes()
            .iter()
            .flat_map(|palette| accents().into_iter().map(move |a| (palette.clone(), a)))
            .map(|(palette, accent)| {
                let start = std::time::Instant::now();
                adjust(&palette, accent.as_deref());
                start.elapsed()
            })
            .max()
            .unwrap();
        eprintln!(
            "slowest compile {slowest:?}, largest sheet {largest} bytes, slowest accent \
             adjustment {adjusting:?}"
        );
    }

    /// The output is a pure function of the typed values: the same settings
    /// give the same bytes; without a palette the scheme, palette and accent
    /// change nothing and structural options never do; with one, the scheme
    /// and the accent change the colours; and each compiled value changes
    /// the bytes.
    #[test]
    fn the_sheet_is_a_function_of_the_typed_values() {
        let base = ThemeSettings::kernel_defaults();
        assert_eq!(
            compile(&base, None, None),
            compile(&base.clone(), None, None)
        );
        let uncompiled = ThemeSettings {
            scheme: Scheme::Dark,
            palette: Some("burrasca".into()),
            accent: Some("#123456".into()),
            sidebar: Some(Sidebar::Right),
            header_style: Some(HeaderStyle::Photo),
            post_list: Some(PostList::Cards),
            featured_images: Some(FeaturedImages::Off),
            ..base.clone()
        };
        assert_eq!(
            compile(&base, None, None),
            compile(&uncompiled, None, None),
            "a theme without palettes compiles no colour; structural options are classes"
        );
        let palette = &fixtures()[0];
        let structural = ThemeSettings {
            sidebar: None,
            header_style: None,
            post_list: None,
            featured_images: None,
            ..uncompiled.clone()
        };
        assert_eq!(
            compile(
                &uncompiled,
                Some(&sheet_palette(palette, &uncompiled)),
                None
            ),
            compile(
                &structural,
                Some(&sheet_palette(palette, &structural)),
                None
            )
        );
        let sheets: std::collections::HashSet<String> = [
            uncompiled.clone(),
            ThemeSettings {
                scheme: Scheme::Device,
                ..uncompiled.clone()
            },
            ThemeSettings {
                accent: None,
                ..uncompiled.clone()
            },
        ]
        .iter()
        .map(|s| compile(s, Some(&sheet_palette(palette, s)), None))
        .collect();
        assert_eq!(sheets.len(), 3);
        let all = every_compiled_combination();
        let distinct: std::collections::HashSet<String> =
            all.iter().map(|s| compile(s, None, None)).collect();
        // Every heading and body pair is its own sheet: nine stacks each.
        assert_eq!(distinct.len(), 6 * 3 * 3 * 9 * 9);
    }

    /// The stock sheet (the kernel defaults) declares exactly the values
    /// `static/css/base.css` declares in its `:root`, so a single site
    /// install with no saved settings looks the same with it linked.
    #[test]
    fn the_default_sheet_equals_the_base_css_defaults() {
        let declared = css_root("base.css");
        for (name, value) in root_declarations(&ThemeSettings::kernel_defaults(), None, None) {
            assert_eq!(
                declared.get(name.as_ref()).map(String::as_str),
                Some(value.as_ref()),
                "{name} in base.css's :root"
            );
        }
    }

    /// The declarations of the first `:root` in `static/css/<file>`.
    fn css_root(file: &str) -> HashMap<String, String> {
        let css = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../static/css")
                .join(file),
        )
        .unwrap();
        let root = css
            .split_once(":root {")
            .and_then(|(_, rest)| rest.split_once('}'))
            .map(|(root, _)| root)
            .expect("a :root block");
        root.lines()
            .filter_map(|l| l.trim().strip_suffix(';'))
            .filter_map(|l| l.split_once(": "))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    /// The role `base.css` colours each run of text in a highlighted block
    /// with, as a browser would pick it: of the `pre .tok-` rules whose
    /// classes the innermost span carries, the one with the most classes,
    /// the later on a tie; a span no rule matches takes its parent's, and
    /// text outside every match takes `None` (the block's own colour).
    fn token_roles(html: &str) -> Vec<(String, Option<String>)> {
        let css = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/css/base.css"),
        )
        .unwrap();
        let mut rules: Vec<(Vec<String>, String)> = Vec::new();
        for rule in css.split('}') {
            let Some((selectors, body)) = rule.split_once('{') else {
                continue;
            };
            let Some(role) = body
                .trim()
                .strip_prefix("color: var(--code-")
                .and_then(|r| r.strip_suffix(");"))
            else {
                continue;
            };
            for selector in selectors.split(',') {
                let selector = selector.trim().rsplit("*/").next().unwrap().trim();
                if let Some(classes) = selector.strip_prefix("pre .") {
                    rules.push((
                        classes.split('.').map(String::from).collect(),
                        role.to_string(),
                    ));
                }
            }
        }
        let role_of = |classes: &[&str]| {
            rules
                .iter()
                .enumerate()
                .filter(|(_, (needs, _))| needs.iter().all(|c| classes.contains(&c.as_str())))
                .max_by_key(|(order, (needs, _))| (needs.len(), *order))
                .map(|(_, (_, role))| role.clone())
        };
        let mut stack: Vec<Option<String>> = Vec::new();
        let mut runs = Vec::new();
        let mut rest = html;
        while !rest.is_empty() {
            let (text, tail) = rest.split_at(rest.find('<').unwrap_or(rest.len()));
            if !text.trim().is_empty() {
                let role = stack.iter().rev().find_map(Clone::clone);
                runs.push((text.trim().to_string(), role));
            }
            let Some(tail) = tail.strip_prefix('<') else {
                break;
            };
            let (tag, after) = tail.split_once('>').unwrap();
            if let Some(classes) = tag
                .strip_prefix("span class=\"")
                .and_then(|c| c.strip_suffix('"'))
            {
                stack.push(role_of(&classes.split(' ').collect::<Vec<_>>()));
            } else if tag == "/span" {
                stack.pop();
            }
            rest = after;
        }
        runs
    }

    /// Highlighted Rust takes each role's colour from `base.css`'s map, so a
    /// selector removed or pointed at the wrong role fails here, not only in
    /// a browser.
    #[test]
    fn highlighted_tokens_take_their_roles_colours() {
        let html = crate::content::block_render::code_block(
            "// note\nstruct Point;\nfn add(a: u32) { let s = \"hi\"; 42 }\n",
            "rust",
        );
        let runs = token_roles(&html);
        let role = |text: &str| {
            runs.iter()
                .find(|(run, _)| run == text)
                .unwrap_or_else(|| panic!("no run {text:?} in {runs:?}"))
                .1
                .as_deref()
        };
        for (text, expected) in [
            ("//", "comment"),
            ("note", "comment"),
            ("struct", "keyword"),
            ("Point", "type"),
            ("fn", "keyword"),
            ("add", "function"),
            ("&quot;", "string"),
            ("hi", "string"),
            ("42", "constant"),
            ("{", "punctuation"),
        ] {
            assert_eq!(role(text), Some(expected), "{text:?} in {runs:?}");
        }
    }

    /// Every code token reads at 4.5:1 on every ground code may sit on: for
    /// every palette with every accent an owner might enter, in both modes,
    /// on every surface, with the values the sheet must set set by it; and
    /// the component defaults with and without the stock stylesheet.
    #[test]
    fn every_code_token_reaches_4_5_to_1_on_its_ground() {
        let base = css_root("base.css");
        let mut stock = base.clone();
        stock.extend(css_root("theme.css"));
        // Keep the former mesh minimum as a regression bound for the fallback colours.
        let greys = ["var(--gray-50)", "var(--gray-100)"].map(String::from);
        let stock_grounds = ["var(--gray-50)", "var(--gray-100)", "#ecedfa"].map(String::from);
        let surfaces = SURFACES.map(|name| format!("var(--{name})"));
        let mut cases = vec![
            ("base.css".to_string(), base.clone(), &greys[..]),
            ("stock".to_string(), stock, &stock_grounds[..]),
        ];
        for palette in repository_palettes() {
            for accent in accents() {
                let css = palette_sheet(&palette, Scheme::Device, accent.as_deref());
                for mode in Mode::ALL {
                    let case = format!("{} {} {accent:?}", palette.id, mode.as_str());
                    let sheet = resolve(&css, Some(mode.as_str()), mode);
                    for set in ["--code-l", "--code-c", "--code-keyword", "--code-comment"] {
                        assert!(sheet.contains_key(set), "the sheet sets no {set} ({case})");
                    }
                    let mut props = base.clone();
                    props.extend(sheet);
                    cases.push((case, props, &surfaces[..]));
                }
            }
        }
        for (case, props, grounds) in &cases {
            for role in [
                "keyword",
                "string",
                "constant",
                "function",
                "type",
                "comment",
                "punctuation",
            ] {
                let token = colour(props, &format!("var(--code-{role})")).to_display();
                for ground in grounds.iter() {
                    let ratio = contrast(token, colour(props, ground).to_display());
                    assert!(
                        ratio >= 4.5,
                        "--code-{role} on {ground} is {ratio:.2}:1 ({case})"
                    );
                }
            }
        }
    }

    /// A theme without palettes compiles exactly the part
    /// (c) sheet: one rule and no colour, whatever scheme or accent is
    /// stored.
    #[test]
    fn a_theme_without_palettes_compiles_no_colour() {
        let css = compile(&ThemeSettings::kernel_defaults(), None, None);
        assert_eq!(
            css,
            format!(
                ":root {{\n    --text-scale: 1;\n    --measure: 62ch;\n    --leading: 1.6;\n    \
                 --space-scale: 1;\n    --font-heading: {SYSTEM_SANS};\n    --font-body: \
                 {SYSTEM_SANS};\n    --font-code: {SYSTEM_MONO};\n}}\n"
            )
        );
        for scheme in Scheme::ALL {
            let settings = ThemeSettings {
                scheme: *scheme,
                accent: Some("#aa3300".into()),
                ..ThemeSettings::kernel_defaults()
            };
            assert_eq!(compile(&settings, None, None), css);
        }
    }

    /// With a palette, every colour property `base.css` reads is set in
    /// both modes from the sheet alone, every palette token is a concrete
    /// OKLCH value in each mode, and no property is an alias of itself.
    #[test]
    fn a_palette_sets_every_colour_base_css_reads_in_both_modes() {
        let colours = base_css_colours();
        for palette in repository_palettes() {
            for scheme in Scheme::ALL {
                let css = palette_sheet(&palette, *scheme, None);
                for rule in parse(&css) {
                    for (name, value) in &rule.declarations {
                        assert_ne!(*value, format!("var({name})"), "an identity alias");
                    }
                }
                for mode in Mode::ALL {
                    let props = resolve(&css, Some(mode.as_str()), Mode::Light);
                    let at = format!("{} {scheme:?} {}", palette.id, mode.as_str());
                    for (token, value) in palette.tokens(mode).named() {
                        if token == "accent" {
                            continue;
                        }
                        assert_eq!(props[&format!("--{token}")], value.css(), "{at}");
                    }
                    assert!(props["--accent"].starts_with("oklch("), "{at}");
                    for name in &colours {
                        colour(&props, &format!("var({name})"));
                    }
                }
            }
        }
    }

    /// Every pair `base.css` draws meets its threshold, for every palette in
    /// both modes and with every accent an owner might enter.
    #[test]
    fn every_pair_base_css_draws_meets_its_threshold() {
        let pairs = pairs();
        for palette in repository_palettes() {
            for accent in accents() {
                let css = palette_sheet(&palette, Scheme::Device, accent.as_deref());
                for mode in Mode::ALL {
                    let props = resolve(&css, Some(mode.as_str()), mode);
                    for (fg, bg, least) in &pairs {
                        let ratio = contrast_of(&props, fg, bg);
                        assert!(
                            ratio >= *least,
                            "{fg} on {bg} is {ratio:.2}:1, under {least}:1 ({} {} {accent:?})",
                            palette.id,
                            mode.as_str()
                        );
                    }
                    // A hovered primary button, drawn at its opacity over
                    // the page or a card.
                    let alpha: f64 = props["--button-hover-opacity"].parse().unwrap();
                    for backdrop in ["--gray-50", "--surface"] {
                        let behind = colour(&props, &format!("var({backdrop})")).to_display();
                        let over = |name: &str| -> [f64; 3] {
                            let drawn = colour(&props, &format!("var({name})")).to_display();
                            std::array::from_fn(|i| {
                                linear_from_srgb(
                                    alpha * srgb_from_linear(drawn[i])
                                        + (1.0 - alpha) * srgb_from_linear(behind[i]),
                                )
                            })
                        };
                        let ratio = contrast(over("--on-primary"), over("--gradient-primary"));
                        assert!(
                            ratio >= 4.5,
                            "--on-primary on a hovered --gradient-primary over {backdrop} is \
                             {ratio:.2}:1 ({} {} {accent:?})",
                            palette.id,
                            mode.as_str()
                        );
                    }
                }
            }
        }
    }

    /// The fills the palette check holds to their contrast
    /// (`Tokens::check`) are the fills the sheet draws.
    #[test]
    fn the_palette_check_mixes_the_fills_the_sheet_draws() {
        for palette in fixtures() {
            let css = palette_sheet(&palette, Scheme::Device, None);
            for mode in Mode::ALL {
                let props = resolve(&css, Some(mode.as_str()), mode);
                let t = palette.tokens(mode);
                let surface = t.surface.to_oklab();
                let fills = [
                    ("--message-error-bg", t.error, STATE_FILL),
                    ("--notice-error-bg", t.error, STATE_FILL),
                    ("--message-ok-bg", t.ok, STATE_FILL),
                    ("--notice-ok-bg", t.ok, STATE_FILL),
                    ("--message-warn-bg", t.warn, STATE_FILL),
                    ("--notice-warn-bg", t.warn, STATE_FILL),
                    ("--button-secondary", t.text, BUTTON_SECONDARY),
                    ("--button-secondary-hover", t.text, BUTTON_SECONDARY_HOVER),
                ];
                for (name, ink, share) in fills {
                    let drawn = colour(&props, &format!("var({name})"));
                    let checked = ink.to_oklab().mix(surface, share);
                    assert!(
                        (drawn.l - checked.l).abs() < 1e-12
                            && (drawn.a - checked.a).abs() < 1e-12
                            && (drawn.b - checked.b).abs() < 1e-12,
                        "{name} in {}",
                        mode.as_str()
                    );
                }
                assert_eq!(
                    props["--gradient-hero"],
                    "linear-gradient(var(--surface-header), var(--surface-header))"
                );
            }
        }
    }

    /// Each owner scheme against each reader choice (none stored, light,
    /// dark, device) on a light and on a dark device: the page colour and
    /// the `color-scheme` the root resolves to. "Device" follows the device
    /// even on a site fixed to the other mode, and with none stored the
    /// page follows the owner.
    #[test]
    fn the_owner_scheme_and_the_reader_choice_resolve_as_designed() {
        for palette in fixtures() {
            for owner in Scheme::ALL {
                let css = palette_sheet(&palette, *owner, None);
                for chosen in [None, Some("light"), Some("dark"), Some("device")] {
                    for device in Mode::ALL {
                        let props = resolve(&css, chosen, device);
                        let want = expected_mode(*owner, chosen, device);
                        let at = format!(
                            "{} owner {owner:?}, chosen {chosen:?}, device {}",
                            palette.id,
                            device.as_str()
                        );
                        assert_eq!(props["--page"], palette.tokens(want).page.css(), "{at}");
                        assert_eq!(
                            used_scheme(&props["color-scheme"], device),
                            want.as_str(),
                            "{at}"
                        );
                    }
                }
            }
        }
    }

    /// The owner's accent, adjusted to the palette per mode, is the
    /// sheet's `--accent` in that mode, with that mode's `--on-accent`.
    #[test]
    fn an_adjusted_accent_is_compiled_per_mode() {
        let palette = &fixtures()[0];
        let accent = "#00ff7f";
        let adjusted = adjust(palette, Some(accent));
        assert!(adjusted.light.moved && adjusted.dark.accent != adjusted.light.accent);
        let css = palette_sheet(palette, Scheme::Device, Some(accent));
        for mode in Mode::ALL {
            let props = resolve(&css, Some(mode.as_str()), mode);
            let want = adjusted.mode(mode);
            assert_eq!(props["--accent"], want.accent.css());
            assert_eq!(props["--on-accent"], want.on_accent.css());
            assert_eq!(props["--primary"], "var(--accent)");
            assert_eq!(props["--on-primary"], "var(--on-accent)");
        }
    }

    /// A compile reads the code colours the sheet palette found and searches
    /// for none of its own, so a rebuild that reuses a site's sheet palette
    /// repeats no search however many distinct palettes the sites hold.
    #[test]
    fn a_compile_reads_the_code_colours_its_sheet_palette_found() {
        let palette = &fixtures()[0];
        let settings = ThemeSettings {
            scheme: Scheme::Device,
            palette: Some(palette.id.clone()),
            ..ThemeSettings::kernel_defaults()
        };
        let mut sheet = sheet_palette(palette, &settings);
        for mode in Mode::ALL {
            assert_eq!(
                sheet.code(mode),
                palette.tokens(mode).code_lightness_chroma()
            );
        }
        sheet.code = [(0.123, 0.0123), (0.877, 0.0877)];
        let css = compile(&settings, Some(&sheet), None);
        for (mode, (l, c)) in [
            (Mode::Light, (0.123, 0.0123)),
            (Mode::Dark, (0.877, 0.0877)),
        ] {
            let props = resolve(&css, Some(mode.as_str()), mode);
            assert_eq!(props["--code-l"], l.to_string(), "{mode:?}");
            assert_eq!(props["--code-c"], c.to_string(), "{mode:?}");
        }
    }

    #[test]
    fn stock_palette_passes_in_both_modes() {
        let schema = ThemeSchema::default();
        let palette = schema.palette(&schema.defaults).unwrap();
        assert_eq!(palette.id, "stock");
        palette.check().unwrap();
    }

    /// Stock drew only light colours, so a stock site that chose nothing
    /// stays light on a dark device; a reader who picks dark gets dark.
    #[test]
    fn stock_without_settings_stays_light_on_a_dark_device() {
        let schema = ThemeSchema::default();
        let palette = SheetPalette::new(&schema, &schema.defaults).unwrap();
        let css = compile(&schema.defaults, Some(&palette), None);
        for (chosen, want) in [(None, Mode::Light), (Some("dark"), Mode::Dark)] {
            let props = resolve(&css, chosen, Mode::Dark);
            let page = palette.palette.tokens(want).page.css();
            assert_eq!(props["--page"], page, "{chosen:?}");
        }
    }

    /// Every CSS named colour, which a value may not hold.
    const NAMED_COLOURS: &str = "aliceblue antiquewhite aqua aquamarine azure beige bisque \
        black blanchedalmond blue blueviolet brown burlywood cadetblue chartreuse chocolate \
        coral cornflowerblue cornsilk crimson cyan darkblue darkcyan darkgoldenrod darkgray \
        darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid darkred \
        darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise \
        darkviolet deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite \
        forestgreen fuchsia gainsboro ghostwhite gold goldenrod gray green greenyellow grey \
        honeydew hotpink indianred indigo ivory khaki lavender lavenderblush lawngreen \
        lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow lightgray lightgreen \
        lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray \
        lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon \
        mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue \
        mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream mistyrose \
        moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid \
        palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink \
        plum powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon \
        sandybrown seagreen seashell sienna silver skyblue slateblue slategray slategrey snow \
        springgreen steelblue tan teal thistle tomato turquoise violet wheat white whitesmoke \
        yellow yellowgreen";

    /// The first literal colour in a declaration of `css` whose property
    /// `keep` refuses: a hex, a colour function or a named colour.
    fn literal_colour(css: &str, keep: impl Fn(&str) -> bool) -> Option<String> {
        let comments = regex::Regex::new(r"(?s)/\*.*?\*/").unwrap();
        let declaration = regex::Regex::new(r"[;{]\s*([-a-zA-Z]+)\s*:\s*([^;{}]+)").unwrap();
        let literal = regex::Regex::new(&format!(
            r"(?i)#[0-9a-f]{{3,8}}\b|(?:^|[^-\w])(?:(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(|(?:{})(?:$|[^-\w]))",
            NAMED_COLOURS.split_whitespace().collect::<Vec<_>>().join("|")
        ))
        .unwrap();
        let css = comments.replace_all(css, "");
        declaration
            .captures_iter(&css)
            .filter(|c| keep(&c[1]))
            .find(|c| literal.is_match(&c[2]))
            .map(|c| c[0].to_string())
    }

    /// Stock's stylesheet holds no literal colour, and its compiled sheet
    /// none outside the token declarations.
    #[test]
    fn stock_styles_use_tokens_for_every_colour() {
        let css = include_str!("../../../../static/css/theme.css");
        assert_eq!(literal_colour(css, |_| true), None);
        let schema = ThemeSchema::default();
        let palette = SheetPalette::new(&schema, &schema.defaults).unwrap();
        let sheet = compile(&schema.defaults, Some(&palette), None);
        let not_token = |property: &str| !property.starts_with("--");
        assert_eq!(literal_colour(&sheet, not_token), None);
        for planted in [
            "color: rebeccapurple",
            "background: oklch(0.5 0.1 30)",
            "fill: #abc",
        ] {
            let css = format!("{sheet}\n.x {{ {planted}; }}");
            assert!(literal_colour(&css, not_token).is_some(), "{planted}");
        }
    }

    /// An owner's own colours replace the chosen palette's tokens in both
    /// modes; the sheet holds the derived numbers and none of the owner's
    /// strings. Unset, the theme's palette compiles as before.
    #[test]
    fn own_colours_compile_in_both_modes_and_no_owner_string_reaches_the_sheet() {
        let own = CustomPalette {
            page: "#fff8e7".into(),
            text: "#2b2118".into(),
            accent: "#b5451b".into(),
        };
        let derived = crate::theme::derive::derive(&own).unwrap().palette;
        for schema in [rich(), ThemeSchema::default()] {
            let unset = schema.defaults.clone();
            assert_eq!(
                SheetPalette::new(&schema, &unset)
                    .map(|p| p.palette)
                    .as_ref(),
                schema.palette(&unset)
            );
            let settings = ThemeSettings {
                custom_palette: Some(own.clone()),
                ..unset
            };
            let palette = SheetPalette::new(&schema, &settings).unwrap();
            assert_eq!(palette.palette, derived);
            let css = compile(&settings, Some(&palette), None);
            check_sheet(&css, RULE_COUNT);
            for mode in Mode::ALL {
                let props = resolve(&css, Some(mode.as_str()), mode);
                let tokens = derived.tokens(mode);
                assert_eq!(props["--page"], tokens.page.css(), "{}", mode.as_str());
                assert_eq!(props["--text"], tokens.text.css(), "{}", mode.as_str());
                assert_eq!(props["--accent"], tokens.accent.css(), "{}", mode.as_str());
            }
            for hex in [&own.page, &own.text, &own.accent] {
                assert!(!css.contains(hex.as_str()), "{hex} reached the sheet");
            }
        }
    }

    #[test]
    fn only_a_hash_and_css_is_a_sheet_file_name() {
        let hash = sheet_hash("x");
        assert_eq!(hash.len(), 64);
        assert_eq!(
            hash_of_file_name(&format!("{hash}.css")),
            Some(hash.as_str())
        );
        for bad in [
            hash.clone(),
            format!("{}.css", hash.to_uppercase()),
            format!("{}.css", &hash[1..]),
            format!("{hash}0.css"),
            format!("{hash}.css.map"),
            format!("{}g.css", &hash[1..]),
            format!("../{hash}.css"),
            format!("{hash}.CSS"),
            "preview.css".to_string(),
            ".css".to_string(),
        ] {
            assert_eq!(hash_of_file_name(&bad), None, "{bad}");
        }
        assert!(is_sheet_hash(&hash));
        assert!(!is_sheet_hash(&hash.to_uppercase()));
    }

    /// Strings an attacker would try in a stylesheet.
    const NASTY: &[&str] = &[
        "}",
        ";",
        "</style>",
        "url(",
        "url(https://evil.example/x.png)",
        "@import 'https://evil.example/x.css';",
        "\\",
        "\\7d",
        "\0",
        "\n",
        "\r\n",
        "\u{2028}",
        "\u{feff}",
        "dark;}body{display:none",
        "1.05;}*{background:url(x)}",
        "62ch",
        "expression(alert(1))",
        "\"",
        "'",
        "/*",
        "<script>alert(1)</script>",
    ];

    /// Every spelling a valid value has, so the generator often makes
    /// settings that validate.
    const SPELLINGS: &[&str] = &[
        "device",
        "light",
        "dark",
        "narrow",
        "medium",
        "wide",
        "airy",
        "regular",
        "compact",
        "none",
        "left",
        "right",
        "plain",
        "photo",
        "log",
        "cards",
        "full",
        "on",
        "off",
        "literata",
        "source-serif-4",
        "public-sans",
        "system-sans",
        "system-serif",
        "atkinson-hyperlegible-next",
        "jetbrains-mono",
        "bonaccia",
        "burrasca",
        "#00ff7f",
        "#ABCDEF",
        "",
    ];

    fn string() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(NASTY).prop_map(str::to_string),
            prop::sample::select(SPELLINGS).prop_map(str::to_string),
            // A valid spelling with something nasty after it.
            (prop::sample::select(SPELLINGS), prop::sample::select(NASTY))
                .prop_map(|(a, b)| format!("{a}{b}")),
            any::<String>(),
            "\\PC{0,24}",
        ]
    }

    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|n| json!(n)),
            prop::sample::select(&[1.0, 1.05, 1.1, 1.15, 1.2, 1.25, 1.3, 0.5, -1.0, 1e300][..])
                .prop_map(|n| json!(n)),
            string().prop_map(Value::String),
        ];
        leaf.prop_recursive(3, 16, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map(string(), inner, 0..4)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    /// Arbitrary JSON as every setting: each known key, sometimes an unknown
    /// one, each with any JSON value, valid spellings and nasty strings
    /// weighted in.
    fn settings_input() -> impl Strategy<Value = Value> {
        let keys = super::super::settings::FIELDS
            .iter()
            .map(|k| k.to_string())
            .chain(["logo".to_string(), "</style>".to_string()])
            .collect::<Vec<_>>();
        let value = prop_oneof![
            3 => string().prop_map(Value::String),
            2 => json_value(),
            1 => prop::sample::select(&[1.0, 1.05, 1.1, 1.15, 1.2, 1.25][..]).prop_map(|n| json!(n)),
        ];
        let arbitrary = prop::collection::btree_map(prop::sample::select(keys), value, 0..10)
            .prop_map(|m| Value::Object(m.into_iter().collect()));
        prop_oneof![
            3 => arbitrary,
            1 => compiled_values(),
        ]
    }

    /// Some of the compiled settings, each a value `rich()` accepts, so a
    /// share of the cases validates with values of its own in the sheet.
    fn compiled_values() -> impl Strategy<Value = Value> {
        fn pick(options: &'static [&'static str]) -> impl Strategy<Value = Option<Value>> {
            prop::option::of(prop::sample::select(options).prop_map(|s| json!(s)))
        }
        const FONTS: &[&str] = &["literata", "source-serif-4", "public-sans"];
        (
            prop::option::of(
                prop::sample::select(&[1.0, 1.05, 1.1, 1.15, 1.2, 1.25][..]).prop_map(|n| json!(n)),
            ),
            pick(&["narrow", "medium", "wide"]),
            pick(&["airy", "regular", "compact"]),
            pick(FONTS),
            pick(FONTS),
            pick(&["device", "light", "dark"]),
            pick(&["bonaccia", "burrasca"]),
            pick(&["#00ff7f", "#AA3300", ""]),
            // Rarely: deriving a palette is most of a case's cost.
            prop::option::weighted(
                0.1,
                prop::sample::select(vec![
                    json!(""),
                    json!({ "page": "#FFF8E7", "text": "#2b2118", "accent": "#b5451b" }),
                ]),
            ),
        )
            .prop_map(
                |(size, line, density, heading, body, scheme, palette, accent, custom_palette)| {
                    let fields = [
                        ("text_size", size),
                        ("line_length", line),
                        ("density", density),
                        ("font_heading", heading),
                        ("font_body", body),
                        ("scheme", scheme),
                        ("palette", palette),
                        ("accent", accent),
                        ("custom_palette", custom_palette),
                    ];
                    Value::Object(
                        fields
                            .into_iter()
                            .filter_map(|(key, value)| Some((key.to_string(), value?)))
                            .collect(),
                    )
                },
            )
    }

    /// The kernel default schema and `rich()`, built once for the whole
    /// property rather than on each of its 4096 cases.
    static PROPERTY_SCHEMAS: std::sync::LazyLock<[ThemeSchema; 2]> =
        std::sync::LazyLock::new(|| [ThemeSchema::default(), rich()]);

    proptest! {
        #![proptest_config(ProptestConfig { cases: 4096, ..ProptestConfig::default() })]

        /// Either validation refuses the input, or the compiled sheet has
        /// only allowed characters besides the kernel's static strings, the
        /// expected rule count, no free string from the input, and is byte
        /// for byte the compilation of the typed settings the validator
        /// returned, read back from storage as a render would.
        #[test]
        fn css_injection_is_refused_or_compiles_from_typed_values_only(raw in settings_input()) {
            for schema in PROPERTY_SCHEMAS.iter() {
                let Ok(settings) = ThemeSettings::validate(schema, &raw) else {
                    continue;
                };
                let palette = SheetPalette::new(schema, &settings);
                let css = compile(&settings, palette.as_ref(), None);
                check_sheet(&css, if palette.is_some() { RULE_COUNT } else { 1 });
                let (read, issues) = ThemeSettings::read(schema, &settings.to_stored());
                prop_assert!(issues.is_empty(), "{issues:?}");
                prop_assert_eq!(&css, &compile(&read, SheetPalette::new(schema, &read).as_ref(), None));
                // A sheet made from the kernel defaults with only the
                // compiled fields copied over is the same sheet: nothing
                // else of the input reaches it.
                let typed_only = ThemeSettings {
                    text_size: settings.text_size,
                    line_length: settings.line_length,
                    density: settings.density,
                    font_heading: settings.font_heading,
                    font_body: settings.font_body,
                    scheme: settings.scheme,
                    palette: settings.palette.clone(),
                    accent: settings.accent.clone(),
                    custom_palette: settings.custom_palette.clone(),
                    ..ThemeSettings::kernel_defaults()
                };
                // `SheetPalette::new` reads only `palette`, `accent` and
                // `custom_palette`, which `typed_only` clones from
                // `settings`: its palette is the one derived above
                // (`the_palette_ignores_every_uncompiled_setting`).
                prop_assert_eq!(&css, &compile(&typed_only, palette.as_ref(), None));
                let nested = raw.as_object().unwrap().values().flat_map(|value| match value {
                    Value::Object(inner) => inner.values().collect(),
                    other => vec![other],
                });
                for value in nested {
                    if let Value::String(s) = value
                        && s.len() >= 2
                        && !SPELLINGS.contains(&s.as_str())
                    {
                        prop_assert!(!css.contains(s.as_str()), "{s:?} reached the sheet");
                    }
                }
            }
        }
    }

    /// The property test's generator reaches the valid path with values of
    /// its own in the sheet: without that it would pass by refusing
    /// everything, or by accepting only inputs that compile to the defaults.
    #[test]
    fn the_generator_makes_settings_that_validate() {
        use proptest::strategy::ValueTree;
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        let strategy = settings_input();
        let schema = rich();
        let defaults = compile(
            &schema.defaults,
            SheetPalette::new(&schema, &schema.defaults).as_ref(),
            None,
        );
        let mut compiled_values = 0;
        for _ in 0..2000 {
            let raw = strategy.new_tree(&mut runner).unwrap().current();
            // Counted only when the input's own values reached the sheet:
            // an empty object, or one whose values all equal the defaults,
            // validates without exercising them.
            if let Ok(settings) = ThemeSettings::validate(&schema, &raw)
                && compile(
                    &settings,
                    SheetPalette::new(&schema, &settings).as_ref(),
                    None,
                ) != defaults
            {
                compiled_values += 1;
            }
        }
        assert!(
            compiled_values > 100,
            "only {compiled_values} of 2000 validate with a compiled value of their own"
        );
    }

    /// The palette a sheet compiles with depends on no setting the sheet
    /// leaves out: each value of each uncompiled setting, and all of them
    /// set at once, derive the palette the compiled settings alone derive.
    /// The injection property relies on this when it compiles its typed-only
    /// sheet with the palette of the validated settings.
    #[test]
    fn the_palette_ignores_every_uncompiled_setting() {
        let own = CustomPalette {
            page: "#fff8e7".into(),
            text: "#2b2118".into(),
            accent: "#b5451b".into(),
        };
        // Each value of each uncompiled setting alone, then the last value
        // of every one together.
        let uncompiled = |compiled: &ThemeSettings| {
            let base = || compiled.clone();
            let mut out = Vec::new();
            out.extend(Sidebar::ALL.iter().map(|v| ThemeSettings {
                sidebar: Some(*v),
                ..base()
            }));
            out.extend(HeaderStyle::ALL.iter().map(|v| ThemeSettings {
                header_style: Some(*v),
                ..base()
            }));
            out.extend(PostList::ALL.iter().map(|v| ThemeSettings {
                post_list: Some(*v),
                ..base()
            }));
            out.extend(FeaturedImages::ALL.iter().map(|v| ThemeSettings {
                featured_images: Some(*v),
                ..base()
            }));
            out.push(ThemeSettings {
                sidebar: Sidebar::ALL.last().copied(),
                header_style: HeaderStyle::ALL.last().copied(),
                post_list: PostList::ALL.last().copied(),
                featured_images: FeaturedImages::ALL.last().copied(),
                ..base()
            });
            out
        };
        for schema in [ThemeSchema::default(), rich()] {
            for palette in [None, Some("bonaccia"), Some("burrasca")] {
                for accent in [None, Some("#aa3300")] {
                    for custom_palette in [None, Some(own.clone())] {
                        let compiled = ThemeSettings {
                            palette: palette.map(String::from),
                            accent: accent.map(String::from),
                            custom_palette,
                            ..ThemeSettings::kernel_defaults()
                        };
                        let expected = compile(
                            &compiled,
                            SheetPalette::new(&schema, &compiled).as_ref(),
                            None,
                        );
                        for settings in uncompiled(&compiled) {
                            assert_eq!(
                                compile(
                                    &compiled,
                                    SheetPalette::new(&schema, &settings).as_ref(),
                                    None
                                ),
                                expected,
                                "{settings:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    fn fonts(heading: FontId, body: FontId) -> ThemeSettings {
        ThemeSettings {
            font_heading: heading,
            font_body: body,
            ..ThemeSettings::kernel_defaults()
        }
    }

    #[test]
    fn a_sheet_with_web_faces_loads_each_used_file_with_a_metric_matched_fallback() {
        let css = compile(&fonts(FontId::Fraunces, FontId::Literata), None, None);
        // The heading's roman and the body's roman and italic, each with a
        // fallback face.
        assert_eq!(css.matches("@font-face {").count(), 6, "{css}");
        assert_eq!(css.matches("font-display: optional;").count(), 3, "{css}");
        assert_eq!(css.matches("src: url(/static/fonts/").count(), 3, "{css}");
        assert_eq!(css.matches("src: local(").count(), 3, "{css}");
        for url in [
            "/static/fonts/fraunces/roman.woff2?v=",
            "/static/fonts/literata/roman.woff2?v=",
            "/static/fonts/literata/italic.woff2?v=",
        ] {
            assert_eq!(css.matches(url).count(), 1, "{url} in\n{css}");
        }
        assert!(
            css.contains("    --font-heading: \"Fraunces\", \"Fraunces Fallback\", ui-serif"),
            "{css}"
        );
        assert!(
            css.contains("    --font-body: \"Literata\", \"Literata Fallback\", ui-serif"),
            "{css}"
        );
    }

    #[test]
    fn a_file_two_roles_share_loads_once() {
        let css = compile(&fonts(FontId::Literata, FontId::Literata), None, None);
        assert_eq!(css.matches("@font-face {").count(), 4, "{css}");
    }

    #[test]
    fn a_sheet_on_system_stacks_has_no_font_face() {
        for (heading, body) in [
            (FontId::SystemSans, FontId::SystemSans),
            (FontId::SystemSerif, FontId::SystemSans),
            (FontId::SystemSans, FontId::SystemSerif),
            (FontId::SystemSerif, FontId::SystemSerif),
        ] {
            let css = compile(&fonts(heading, body), None, None);
            assert!(!css.contains("@font-face"), "{css}");
            assert!(css.contains(&format!("--font-heading: {};", heading.stack())));
            assert!(css.contains(&format!("--font-body: {};", body.stack())));
        }
    }

    /// The theme's web monospace loads only when heading, body and code
    /// together name at most two web families.
    #[test]
    fn the_web_monospace_loads_only_within_two_web_families() {
        let code = FontId::JetbrainsMono;
        let mut loads = 0;
        for heading in FontId::ALL {
            for body in FontId::ALL {
                let css = compile(&fonts(*heading, *body), None, Some(code));
                let others: std::collections::HashSet<_> = [heading, body]
                    .into_iter()
                    .filter(|font| font.face().web && **font != code)
                    .collect();
                let code_is_a_role = *heading == code || *body == code;
                let expected = code_is_a_role || others.len() < 2;
                assert_eq!(
                    css.contains(&format!("--font-code: {};", code.stack())),
                    expected,
                    "{heading:?} {body:?}"
                );
                if !expected {
                    assert!(css.contains(&format!("--font-code: {SYSTEM_MONO};")));
                    assert!(!css.contains("jetbrains-mono"), "{heading:?} {body:?}");
                }
                loads += usize::from(expected);
            }
        }
        assert!(loads > 0 && loads < 81, "both outcomes are exercised");
        let none = compile(&fonts(FontId::SystemSans, FontId::SystemSans), None, None);
        assert!(none.contains(&format!("--font-code: {SYSTEM_MONO};")));
    }
}
