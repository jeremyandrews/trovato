//! The per blog stylesheet compiler (themes part (c), `docs/design/themes.md`,
//! "Compilation (part (c))").
//!
//! A blog's validated [`ThemeSettings`] compile, on save, to a small sheet of
//! custom properties served at `/_theme/{sha256}.css`. Every value in it goes
//! through a typed function of this module, built from an enum or a number:
//! [`TextSize::css`], [`Measure::css`], [`Density::spacing`] with
//! [`Spacing`]'s two numbers, and [`FontId::stack`]. `format!` is used on
//! numeric types only, and the only strings that reach the sheet are the
//! kernel's own `&'static str`. No stored string is ever concatenated into
//! the CSS: the output is a function of the typed values alone, which the
//! injection property test below proves against arbitrary JSON.
//!
//! Part (c) compiles every setting part (b) defines that already has a CSS
//! meaning: text size, line length, density and the fonts (system stacks
//! only; part (e) adds the web fonts). Palettes, the accent and the light
//! and dark blocks are part (d)'s: `scheme_blocks` is where it emits them,
//! and it returns none here.

use std::borrow::Cow;

use sha2::{Digest, Sha256};

use super::settings::{Density, FontId, LineLength, TextSize, ThemeSettings};

/// The compiler's version, stored beside each hash (`theme_css.<machine
/// name>` = `{ "sha256", "compiler", "settings_rev" }`). Bump it whenever the
/// compiled output for the same settings changes, so a recompile may replace
/// a hash an older compiler stored, and an older binary never replaces a
/// newer one's (`choice::store_recompiled`).
pub const COMPILER: u32 = 1;

/// The number of rules a compiled sheet holds: the `:root` block, plus the
/// scheme blocks part (d) adds. A test asserts it, so part (d) changes it on
/// purpose.
pub const RULE_COUNT: usize = 1;

/// The system sans serif stack, the same as `static/css/base.css`'s `body`.
pub const SYSTEM_SANS: &str = "-apple-system, BlinkMacSystemFont, \"Segoe UI\", Roboto, \"Helvetica Neue\", Arial, sans-serif";

/// The system serif stack.
pub const SYSTEM_SERIF: &str =
    "ui-serif, \"Iowan Old Style\", \"Palatino Linotype\", Palatino, Georgia, serif";

/// The system monospace stack (`docs/design/themes.md`, "Fonts (part (e))").
pub const SYSTEM_MONO: &str = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";

/// Every string the compiler may put in a sheet that is not made of the
/// characters `[a-z0-9#%.,()\-:;{}\s]`: the font stacks. The injection test
/// removes these and then checks every remaining character.
pub const STATIC_STRINGS: &[&str] = &[SYSTEM_SANS, SYSTEM_SERIF, SYSTEM_MONO];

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
    /// The font's stack. System stacks only for now: a web face is its
    /// system fallback (a serif face the serif stack, a sans face the sans
    /// one, the code face the monospace one) until part (e) bundles the files
    /// and adds the `@font-face` rules.
    pub fn stack(self) -> &'static str {
        match self {
            FontId::AtkinsonHyperlegibleNext | FontId::PublicSans | FontId::SystemSans => {
                SYSTEM_SANS
            }
            FontId::Literata
            | FontId::SourceSerif4
            | FontId::Fraunces
            | FontId::Newsreader
            | FontId::SystemSerif => SYSTEM_SERIF,
            FontId::JetbrainsMono => SYSTEM_MONO,
        }
    }
}

/// The `:root` declarations: every compiled setting, each from its typed
/// function. Part (d) adds the `var()` and `color-mix()` aliases of the
/// palette tokens here, once, for every component property `static/css/
/// base.css` reads.
fn root_declarations(settings: &ThemeSettings) -> Vec<(&'static str, Cow<'static, str>)> {
    let spacing = settings.density.spacing();
    vec![
        ("--text-scale", settings.text_size.css().into()),
        ("--measure", settings.line_length.measure().css().into()),
        ("--leading", spacing.leading_css().into()),
        ("--space-scale", spacing.scale_css().into()),
        ("--font-heading", settings.font_heading.stack().into()),
        ("--font-body", settings.font_body.stack().into()),
        // A theme's web code face is part (e)'s; until then every theme's
        // code is the system monospace stack.
        ("--font-code", SYSTEM_MONO.into()),
    ]
}

/// The scheme blocks: the extension point part (d) fills with the palette
/// tokens and the per mode derived values (`docs/design/themes.md`, "Light
/// and dark (part (d))"). Part (c) emits no colour, so none.
fn scheme_blocks(_settings: &ThemeSettings) -> Vec<String> {
    Vec::new()
}

/// Compile `settings` to the blog's stylesheet. A pure function of the typed
/// values: the same settings always give the same bytes.
pub fn compile(settings: &ThemeSettings) -> String {
    let mut css = String::with_capacity(512);
    css.push_str(":root {\n");
    for (name, value) in root_declarations(settings) {
        css.push_str("    ");
        css.push_str(name);
        css.push_str(": ");
        css.push_str(&value);
        css.push_str(";\n");
    }
    css.push_str("}\n");
    for block in scheme_blocks(settings) {
        css.push_str(&block);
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
        FeaturedImages, HeaderStyle, ManifestOptions, ManifestSettings, PostList, SettingsInput,
        Sidebar, ThemeSchema,
    };
    use super::*;
    use crate::theme::accent::tests::hue_wheel;
    use crate::theme::colour::Oklab;
    use crate::theme::palette::tests::{fixtures, repository_palettes};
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
            tokens: Default::default(),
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
        for s in STATIC_STRINGS {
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
                let (a, b) = (eval(props, a, depth + 1), eval(props, b, depth + 1));
                return Oklab {
                    l: a.l * p + b.l * (1.0 - p),
                    a: a.a * p + b.a * (1.0 - p),
                    b: a.b * p + b.b * (1.0 - p),
                };
            }
            Oklch::parse(value)
                .unwrap_or_else(|| panic!("{value} is not a colour"))
                .to_oklab()
        }
        eval(props, value, 0)
    }

    /// WCAG contrast of two properties as `props` computes them, clipped to
    /// sRGB as a display shows them.
    fn contrast_of(props: &HashMap<String, String>, fg: &str, bg: &str) -> f64 {
        let rgb = |name: &str| {
            colour(props, &format!("var({name})"))
                .to_linear()
                .map(|c| c.clamp(0.0, 1.0))
        };
        contrast(rgb(fg), rgb(bg))
    }

    /// The sheet of `palette` with the owner's `scheme` and `accent`.
    fn palette_sheet(palette: &Palette, scheme: Scheme, accent: Option<&str>) -> String {
        let settings = ThemeSettings {
            scheme,
            palette: Some(palette.id.clone()),
            accent: accent.map(str::to_string),
            ..ThemeSettings::kernel_defaults()
        };
        compile(&settings, Some(palette))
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
        assert_eq!(FontId::Literata.stack(), SYSTEM_SERIF);
        assert_eq!(FontId::AtkinsonHyperlegibleNext.stack(), SYSTEM_SANS);
        assert_eq!(FontId::JetbrainsMono.stack(), SYSTEM_MONO);
        for font in FontId::ALL {
            assert!(
                STATIC_STRINGS.contains(&font.stack()),
                "{font:?}: no web font until part (e)"
            );
        }
        let colour = Oklch {
            l: 0.47312,
            c: 0.1,
            h: 235.0,
        };
        assert_eq!(colour.css(), "oklch(0.47312 0.1 235)");
        assert_eq!(Oklch::parse(&colour.css()), Some(colour));
    }

    /// Every valid combination compiles to a sheet of the expected shape, in
    /// under 5 ms and at most 8 KB raw: without a palette every compiled
    /// setting, and with one every palette, scheme and accent with the
    /// longest font stacks.
    #[test]
    fn every_valid_setting_compiles_small_and_fast() {
        let mut cases: Vec<(ThemeSettings, Option<Palette>)> = every_compiled_combination()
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
                    cases.push((settings, Some(palette.clone())));
                }
            }
        }
        let mut slowest = std::time::Duration::ZERO;
        let mut largest = 0;
        for (settings, palette) in &cases {
            // The fastest of three runs: a compile's own time, not a pause
            // of the test thread that happened to fall inside one run.
            let mut fastest = std::time::Duration::MAX;
            let mut css = String::new();
            for _ in 0..3 {
                let start = std::time::Instant::now();
                css = compile(settings, palette.as_ref());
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
        eprintln!("slowest compile {slowest:?}, largest sheet {largest} bytes");
    }

    /// The output is a pure function of the typed values: the same settings
    /// give the same bytes; without a palette the scheme, palette and accent
    /// change nothing and structural options never do; with one, the scheme
    /// and the accent change the colours; and each compiled value changes
    /// the bytes.
    #[test]
    fn the_sheet_is_a_function_of_the_typed_values() {
        let base = ThemeSettings::kernel_defaults();
        assert_eq!(compile(&base, None), compile(&base.clone(), None));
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
            compile(&base, None),
            compile(&uncompiled, None),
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
            compile(&uncompiled, Some(palette)),
            compile(&structural, Some(palette))
        );
        let sheets: std::collections::HashSet<String> = [
            ThemeSettings {
                ..uncompiled.clone()
            },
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
        .map(|s| compile(s, Some(palette)))
        .collect();
        assert_eq!(sheets.len(), 3);
        let all = every_compiled_combination();
        let distinct: std::collections::HashSet<String> =
            all.iter().map(|s| compile(s, None)).collect();
        // Web faces share their system stack, so heading and body each give
        // three stacks, not nine.
        assert_eq!(distinct.len(), 6 * 3 * 3 * 3 * 3);
    }

    /// The stock sheet (the kernel defaults) declares exactly the values
    /// `static/css/base.css` declares in its `:root`, so a single site
    /// install with no saved settings looks the same with it linked.
    #[test]
    fn the_default_sheet_equals_the_base_css_defaults() {
        let base_css = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/css/base.css"),
        )
        .unwrap();
        let root = base_css
            .split_once(":root {")
            .and_then(|(_, rest)| rest.split_once('}'))
            .map(|(root, _)| root)
            .expect("base.css has a :root block");
        let declared: HashMap<&str, &str> = root
            .lines()
            .filter_map(|l| l.trim().strip_suffix(';'))
            .filter_map(|l| l.split_once(": "))
            .collect();
        for (name, value) in root_declarations(&ThemeSettings::kernel_defaults(), None) {
            assert_eq!(
                declared.get(name.as_ref()).copied(),
                Some(value.as_ref()),
                "{name} in base.css's :root"
            );
        }
    }

    /// A theme without palettes, stock included, compiles exactly the part
    /// (c) sheet: one rule and no colour, whatever scheme or accent is
    /// stored.
    #[test]
    fn a_theme_without_palettes_compiles_no_colour() {
        let css = compile(&ThemeSettings::kernel_defaults(), None);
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
            assert_eq!(compile(&settings, None), css);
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
                }
            }
        }
    }

    /// Each owner scheme against each reader choice (none stored, light,
    /// dark, device) on a light and on a dark device: the page colour and
    /// the `color-scheme` the root resolves to. "Device" follows the device
    /// even on a blog fixed to the other mode, and with none stored the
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
        )
            .prop_map(
                |(size, line, density, heading, body, scheme, palette, accent)| {
                    let fields = [
                        ("text_size", size),
                        ("line_length", line),
                        ("density", density),
                        ("font_heading", heading),
                        ("font_body", body),
                        ("scheme", scheme),
                        ("palette", palette),
                        ("accent", accent),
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

    proptest! {
        #![proptest_config(ProptestConfig { cases: 4096, ..ProptestConfig::default() })]

        /// Either validation refuses the input, or the compiled sheet has
        /// only allowed characters besides the kernel's static strings, the
        /// expected rule count, no free string from the input, and is byte
        /// for byte the compilation of the typed settings the validator
        /// returned, read back from storage as a render would.
        #[test]
        fn css_injection_is_refused_or_compiles_from_typed_values_only(raw in settings_input()) {
            for schema in [ThemeSchema::default(), rich()] {
                let Ok(settings) = ThemeSettings::validate(&schema, &raw) else {
                    continue;
                };
                let palette = schema.palette(&settings);
                let css = compile(&settings, palette);
                check_sheet(&css, if palette.is_some() { RULE_COUNT } else { 1 });
                let (read, issues) = ThemeSettings::read(&schema, &settings.to_stored());
                prop_assert!(issues.is_empty(), "{issues:?}");
                prop_assert_eq!(&css, &compile(&read, schema.palette(&read)));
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
                    ..ThemeSettings::kernel_defaults()
                };
                prop_assert_eq!(&css, &compile(&typed_only, palette));
                for value in raw.as_object().unwrap().values() {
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
        let defaults = compile(&schema.defaults, schema.palette(&schema.defaults));
        let mut compiled_values = 0;
        for _ in 0..2000 {
            let raw = strategy.new_tree(&mut runner).unwrap().current();
            // Counted only when the input's own values reached the sheet:
            // an empty object, or one whose values all equal the defaults,
            // validates without exercising them.
            if let Ok(settings) = ThemeSettings::validate(&schema, &raw)
                && compile(&settings, schema.palette(&settings)) != defaults
            {
                compiled_values += 1;
            }
        }
        assert!(
            compiled_values > 100,
            "only {compiled_values} of 2000 validate with a compiled value of their own"
        );
    }
}
