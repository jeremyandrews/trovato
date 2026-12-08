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
        FeaturedImages, HeaderStyle, ManifestOptions, ManifestSettings, Palette, PostList,
        SettingsInput, Sidebar, ThemeSchema,
    };
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value, json};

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
            palettes: vec![
                Palette {
                    id: "bonaccia".into(),
                    name: "Bonaccia".into(),
                },
                Palette {
                    id: "burrasca".into(),
                    name: "Burrasca".into(),
                },
            ],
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
    /// taken out: `[a-z0-9#%.,()\-:;{}\s]`.
    fn allowed(c: char) -> bool {
        c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || "#%.,()-:;{}".contains(c)
            || c.is_whitespace()
    }

    /// The sheet is the expected shape: every rule a selector and a block of
    /// `--name: value;` declarations, the number of rules [`RULE_COUNT`],
    /// and nothing outside `allowed` but the kernel's static strings.
    fn check_sheet(css: &str) {
        let mut rest = css.to_string();
        for s in STATIC_STRINGS {
            rest = rest.replace(s, "");
        }
        if let Some(bad) = rest.chars().find(|c| !allowed(*c)) {
            panic!("character {bad:?} outside the allowed set in:\n{css}");
        }
        assert_eq!(css.matches('{').count(), RULE_COUNT, "{css}");
        assert_eq!(css.matches('}').count(), RULE_COUNT, "{css}");
        // Parse it: `:root {`, declarations, `}`.
        let mut lines = css.lines();
        assert_eq!(lines.next(), Some(":root {"));
        let mut closed = false;
        for line in lines {
            if line == "}" {
                closed = true;
                continue;
            }
            assert!(!closed, "text after the last rule: {line}");
            let decl = line
                .strip_prefix("    --")
                .and_then(|l| l.strip_suffix(';'))
                .unwrap_or_else(|| panic!("not a declaration: {line:?}"));
            let (name, value) = decl.split_once(": ").expect("name: value");
            assert!(
                name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
                "{name}"
            );
            assert!(!value.contains([';', '{', '}']), "{value}");
        }
        assert!(closed);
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
    }

    /// Every valid combination compiles to a sheet of the expected shape, in
    /// under 5 ms and at most 8 KB raw.
    #[test]
    fn every_valid_setting_compiles_small_and_fast() {
        let mut slowest = std::time::Duration::ZERO;
        let mut largest = 0;
        for settings in every_compiled_combination() {
            // The fastest of three runs: a compile's own time, not a pause
            // of the test thread that happened to fall inside one run.
            let mut fastest = std::time::Duration::MAX;
            let mut css = String::new();
            for _ in 0..3 {
                let start = std::time::Instant::now();
                css = compile(&settings);
                fastest = fastest.min(start.elapsed());
            }
            slowest = slowest.max(fastest);
            largest = largest.max(css.len());
            check_sheet(&css);
        }
        assert!(
            slowest < std::time::Duration::from_millis(5),
            "slowest compile {slowest:?}"
        );
        assert!(largest <= 8 * 1024, "largest sheet {largest} bytes");
        eprintln!("slowest compile {slowest:?}, largest sheet {largest} bytes");
    }

    /// The output is a pure function of the typed values: the same settings
    /// give the same bytes, settings that differ only in what part (c) does
    /// not compile give the same bytes, and each compiled value changes them.
    #[test]
    fn the_sheet_is_a_function_of_the_typed_values() {
        let base = ThemeSettings::kernel_defaults();
        assert_eq!(compile(&base), compile(&base.clone()));
        let uncompiled = ThemeSettings {
            scheme: super::super::settings::Scheme::Dark,
            palette: Some("burrasca".into()),
            accent: Some("#123456".into()),
            sidebar: Some(Sidebar::Right),
            header_style: Some(HeaderStyle::Photo),
            post_list: Some(PostList::Cards),
            featured_images: Some(FeaturedImages::Off),
            ..base.clone()
        };
        assert_eq!(
            compile(&base),
            compile(&uncompiled),
            "palettes, the accent and the scheme are part (d)'s; structural options are classes"
        );
        let all = every_compiled_combination();
        let distinct: std::collections::HashSet<String> = all.iter().map(compile).collect();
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
        let declared: std::collections::HashMap<&str, &str> = root
            .lines()
            .filter_map(|l| l.trim().strip_suffix(';'))
            .filter_map(|l| l.split_once(": "))
            .collect();
        for (name, value) in root_declarations(&ThemeSettings::kernel_defaults()) {
            assert_eq!(
                declared.get(name).copied(),
                Some(value.as_ref()),
                "{name} in base.css's :root"
            );
        }
    }

    #[test]
    fn the_sheet_has_one_rule_and_no_scheme_block_yet() {
        let css = compile(&ThemeSettings::kernel_defaults());
        assert_eq!(RULE_COUNT, 1, "part (d) changes this on purpose");
        assert!(scheme_blocks(&ThemeSettings::kernel_defaults()).is_empty());
        for colour in ["color", "#", "oklch", "rgb", "@media", "scheme", "accent"] {
            assert!(
                !css.contains(colour),
                "{colour} in a part (c) sheet:\n{css}"
            );
        }
        assert_eq!(
            css,
            format!(
                ":root {{\n    --text-scale: 1;\n    --measure: 62ch;\n    --leading: 1.6;\n    \
                 --space-scale: 1;\n    --font-heading: {SYSTEM_SANS};\n    --font-body: \
                 {SYSTEM_SANS};\n    --font-code: {SYSTEM_MONO};\n}}\n"
            )
        );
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
        )
            .prop_map(|(size, line, density, heading, body)| {
                let fields = [
                    ("text_size", size),
                    ("line_length", line),
                    ("density", density),
                    ("font_heading", heading),
                    ("font_body", body),
                ];
                Value::Object(
                    fields
                        .into_iter()
                        .filter_map(|(key, value)| Some((key.to_string(), value?)))
                        .collect(),
                )
            })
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
                let css = compile(&settings);
                check_sheet(&css);
                let (read, issues) = ThemeSettings::read(&schema, &settings.to_stored());
                prop_assert!(issues.is_empty(), "{issues:?}");
                prop_assert_eq!(&css, &compile(&read));
                // A sheet made from the kernel defaults with only the
                // compiled fields copied over is the same sheet: nothing
                // else of the input reaches it.
                let typed_only = ThemeSettings {
                    text_size: settings.text_size,
                    line_length: settings.line_length,
                    density: settings.density,
                    font_heading: settings.font_heading,
                    font_body: settings.font_body,
                    ..ThemeSettings::kernel_defaults()
                };
                prop_assert_eq!(&css, &compile(&typed_only));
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
        let defaults = compile(&rich().defaults);
        let mut compiled_values = 0;
        for _ in 0..2000 {
            let raw = strategy.new_tree(&mut runner).unwrap().current();
            // Counted only when the input's own values reached the sheet:
            // an empty object, or one whose values all equal the defaults,
            // validates without exercising them.
            if let Ok(settings) = ThemeSettings::validate(&rich(), &raw)
                && compile(&settings) != defaults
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
