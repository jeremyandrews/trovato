//! Palettes (themes part (d), `docs/design/themes.md`, "Colour and contrast
//! (part (d))" and "Light and dark (part (d))"): a light and a dark set of
//! the design's colour tokens, written in OKLCH in `theme.toml`, and the
//! rules a palette must pass before its theme loads.
//!
//! ```toml
//! [[palettes]]
//! id = "bonaccia"
//! name = "Bonaccia"
//! light = { page = "oklch(0.985 0.005 230)", surface = "oklch(0.96 0.012 230)", … }
//! dark = { page = "oklch(0.21 0.015 240)", … }
//! ```
//!
//! (`[palettes.light]` and `[palettes.dark]` tables are the same TOML.) A
//! palette missing a token, with a value not written `oklch(L C H)`, or
//! breaking a rule refuses its theme with the palette, the mode, the rule and
//! the numbers.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::accent;
use super::colour::{Oklab, Oklch, Vision, apca_lc, contrast, distance, luminance};

/// The share of a state colour in its message and notice fills, mixed into
/// the surface.
pub const STATE_FILL: f64 = 0.10;
/// The share of body text in a secondary button's fill, mixed into the
/// surface, at rest and hovered.
pub const BUTTON_SECONDARY: f64 = 0.08;
/// See [`BUTTON_SECONDARY`].
pub const BUTTON_SECONDARY_HOVER: f64 = 0.14;

/// What every code token colour reaches against every surface.
const CODE_CONTRAST: f64 = 4.5;
/// The most chroma the code token roles at a fixed hue are drawn with.
const CODE_CHROMA: f64 = 0.12;
/// The hues of the string, constant, function and type roles, as
/// `static/css/base.css` draws them: `oklch(var(--code-l) var(--code-c) <hue>)`.
pub const CODE_HUES: [f64; 4] = [145.0, 300.0, 230.0, 75.0];
/// The steps a code token search moves in: [`Oklch::DECIMALS`] places, so
/// what is checked is what a sheet writes.
const CODE_STEPS: i32 = 10_000;

/// What [`Tokens::code_lightness_chroma`] found, by the grounds it read. A
/// palette's grounds never change and the search is most of what compiling
/// its sheet costs, so each is searched once; cleared whole at
/// [`CODE_FOUND_LIMIT`].
static CODE_FOUND: LazyLock<Mutex<HashMap<Vec<u64>, (f64, f64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many sets of grounds [`CODE_FOUND`] holds at most: more than every
/// shipped palette's two modes.
const CODE_FOUND_LIMIT: usize = 256;

/// A colour scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    /// Light, then dark.
    pub const ALL: [Self; 2] = [Self::Light, Self::Dark];

    /// `light` or `dark`, as `theme.toml` names its token sets.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// One mode's tokens; each is the custom property of the same name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Tokens {
    pub page: Oklch,
    /// Cards.
    pub surface: Oklch,
    pub surface_quote: Oklch,
    pub surface_code: Oklch,
    pub surface_header: Oklch,
    pub text: Oklch,
    pub text_muted: Oklch,
    pub text_faint: Oklch,
    pub border: Oklch,
    /// The palette's own accent, before any owner's accent is adjusted.
    pub accent: Oklch,
    pub ok: Oklch,
    pub warn: Oklch,
    pub error: Oklch,
    pub diff_add: Oklch,
    pub diff_del: Oklch,
}

/// The surfaces' names, in [`Tokens::surfaces`] order.
pub const SURFACES: [&str; 5] = [
    "page",
    "surface",
    "surface-quote",
    "surface-code",
    "surface-header",
];

impl Tokens {
    /// Everything text and the accent are drawn on.
    pub fn surfaces(&self) -> [Oklch; 5] {
        [
            self.page,
            self.surface,
            self.surface_quote,
            self.surface_code,
            self.surface_header,
        ]
    }

    /// Every token with its name, as the custom property is named without
    /// the leading `--`.
    pub fn named(&self) -> [(&'static str, Oklch); 15] {
        let [page, surface, quote, code, header] = SURFACES;
        [
            (page, self.page),
            (surface, self.surface),
            (quote, self.surface_quote),
            (code, self.surface_code),
            (header, self.surface_header),
            ("text", self.text),
            ("text-muted", self.text_muted),
            ("text-faint", self.text_faint),
            ("border", self.border),
            ("accent", self.accent),
            ("ok", self.ok),
            ("warn", self.warn),
            ("error", self.error),
            ("diff-add", self.diff_add),
            ("diff-del", self.diff_del),
        ]
    }

    /// `--code-l` and `--code-c` (`docs/design/themes.md`, "Code token
    /// colours"): the lightness nearest `--surface-code`'s, towards the text,
    /// at which every fixed hue code role ([`CODE_HUES`]) reaches 4.5:1 on
    /// every surface, and the chroma they share there: `CODE_CHROMA`, or
    /// less where one of the hues would leave the gamut.
    pub fn code_lightness_chroma(&self) -> (f64, f64) {
        // What the search reads: the surfaces, and which side of
        // `--surface-code` the text is on.
        let grounds: Vec<u64> = self
            .surfaces()
            .iter()
            .flat_map(|c| [c.l, c.c, c.h])
            .chain([self.text.l])
            .map(f64::to_bits)
            .collect();
        // A poisoned lock only means another thread panicked holding it; the
        // map is still a valid cache.
        let found = || CODE_FOUND.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&hit) = found().get(&grounds) {
            return hit;
        }
        let searched = self.search_code_lightness_chroma();
        let mut cache = found();
        if cache.len() >= CODE_FOUND_LIMIT {
            cache.clear();
        }
        cache.insert(grounds, searched);
        searched
    }

    fn search_code_lightness_chroma(&self) -> (f64, f64) {
        let steps = f64::from(CODE_STEPS);
        let at = |k: i32| {
            let l = f64::from(k) / steps;
            let c = CODE_HUES
                .iter()
                .map(|&h| {
                    Oklch {
                        l,
                        c: CODE_CHROMA,
                        h,
                    }
                    .fit_gamut()
                    .c
                })
                .fold(CODE_CHROMA, f64::min);
            // Down, so the chroma written stays in the gamut.
            (l, (c * steps).floor() / steps)
        };
        let from = (self.surface_code.l * steps).round() as i32;
        let to = if self.text.l < self.surface_code.l {
            0
        } else {
            CODE_STEPS
        };
        at(nearest_passing(from, to, |k| {
            let (l, c) = at(k);
            CODE_HUES
                .iter()
                .all(|&h| self.reads_on_every_surface(Oklch { l, c, h }.to_oklab()))
        }))
    }

    /// The share of `--text`, in percent to two places, that
    /// `--code-comment` mixes with `--page` in OKLab: the least at which the
    /// comment reaches 4.5:1 on every surface, so it sits on the text to page
    /// line as near the page as it can.
    pub fn comment_percent(&self) -> f64 {
        let percent = |k: i32| f64::from(k) / 100.0;
        let (text, page) = (self.text.to_oklab(), self.page.to_oklab());
        percent(nearest_passing(0, CODE_STEPS, |k| {
            self.reads_on_every_surface(text.mix(page, percent(k) / 100.0))
        }))
    }

    /// Whether `colour`, as a display shows it, reaches 4.5:1 on every
    /// surface: code sits on `--surface-code` in a theme that styles it, and
    /// on the page or a card where one does not.
    fn reads_on_every_surface(&self, colour: Oklab) -> bool {
        let colour = colour.to_display();
        self.surfaces()
            .iter()
            .all(|ground| contrast(colour, ground.to_linear()) >= CODE_CONTRAST)
    }

    /// Every rule of the design but the accent's, which [`accent::check`]
    /// holds; the first broken, with its numbers.
    fn check(&self, mode: Mode) -> Result<(), String> {
        for (name, colour) in self.named() {
            if !colour.in_gamut() {
                let Oklch { l, c, h } = colour;
                return Err(format!(
                    "--{name} oklch({l} {c} {h}) is outside the sRGB gamut"
                ));
            }
        }
        for (name, colour) in SURFACES.into_iter().zip(self.surfaces()) {
            let y = luminance(colour.to_linear());
            match mode {
                Mode::Light if y < 0.5 => {
                    return Err(format!(
                        "--{name} has relative luminance {y:.3}; light mode needs every surface \
                         at 0.5 or more"
                    ));
                }
                Mode::Dark if y > 0.05 => {
                    return Err(format!(
                        "--{name} has relative luminance {y:.3}; dark mode needs every surface \
                         at 0.05 or less"
                    ));
                }
                _ => {}
            }
        }
        if mode == Mode::Dark {
            if self.page.l < 0.18 {
                return Err(format!("--page lightness {:.3} is under 0.18", self.page.l));
            }
            if self.text.l > 0.95 {
                return Err(format!("--text lightness {:.3} is over 0.95", self.text.l));
            }
            for (name, ground) in [("page", self.page), ("surface", self.surface)] {
                let (text, ground) = (self.text.to_linear(), ground.to_linear());
                let ratio = contrast(text, ground);
                if !(7.0..=15.0).contains(&ratio) {
                    return Err(format!(
                        "--text on --{name} is {ratio:.2}:1; body text needs 7:1 to 15:1 in \
                         dark mode"
                    ));
                }
                let lc = apca_lc(text, ground).abs();
                if lc < 75.0 {
                    return Err(format!(
                        "--text on --{name} has APCA Lc {lc:.1}; dark mode needs 75 or more"
                    ));
                }
            }
        }
        let body = 7.0;
        let secondary = 4.5;
        let mut pairs = vec![
            ("text", self.text, "page", self.page, body, "body text"),
            (
                "text",
                self.text,
                "surface",
                self.surface,
                body,
                "body text",
            ),
            (
                "text",
                self.text,
                "diff-add",
                self.diff_add,
                body,
                "body text",
            ),
            (
                "text",
                self.text,
                "diff-del",
                self.diff_del,
                body,
                "body text",
            ),
            (
                "text-muted",
                self.text_muted,
                "page",
                self.page,
                secondary,
                "muted text",
            ),
            (
                "text-muted",
                self.text_muted,
                "surface",
                self.surface,
                secondary,
                "muted text",
            ),
            (
                "text-faint",
                self.text_faint,
                "page",
                self.page,
                secondary,
                "faint text",
            ),
            (
                "text-faint",
                self.text_faint,
                "surface",
                self.surface,
                secondary,
                "faint text",
            ),
        ]
        .into_iter()
        .map(|(fg, f, bg, b, least, role)| (fg, f.to_oklab(), bg, b.to_oklab(), least, role))
        .collect::<Vec<_>>();
        // The rest are held for typical vision, as the compiled sheet's pair
        // test holds them; the simulations above are for body text.
        let every_vision = pairs.len();
        // The hero lens: body and muted text on the header surface.
        for (name, colour) in [("text", self.text), ("text-muted", self.text_muted)] {
            pairs.push((
                name,
                colour.to_oklab(),
                "surface-header",
                self.surface_header.to_oklab(),
                secondary,
                "the hero's text",
            ));
        }
        // What `base.css` draws in a state colour (compile.rs,
        // `COMPONENT_ALIASES`): the colour as text on the page and on cards,
        // and on its message fill, and body text on its notice fill, both
        // fills the colour mixed into the surface at 10%.
        let surface = self.surface.to_oklab();
        for (name, state, fill) in [
            ("ok", self.ok, "ok fill"),
            ("warn", self.warn, "warn fill"),
            ("error", self.error, "error fill"),
        ] {
            let state = state.to_oklab();
            let fill_colour = state.mix(surface, STATE_FILL);
            pairs.extend([
                (
                    name,
                    state,
                    "page",
                    self.page.to_oklab(),
                    secondary,
                    "state text",
                ),
                (name, state, "surface", surface, secondary, "state text"),
                (
                    name,
                    state,
                    fill,
                    fill_colour,
                    secondary,
                    "a message's text",
                ),
                (
                    "text",
                    self.text.to_oklab(),
                    fill,
                    fill_colour,
                    secondary,
                    "a notice's text",
                ),
            ]);
        }
        // A secondary button: body text mixed into the surface, 8% at rest
        // and 14% hovered, under body and muted text.
        let text = self.text.to_oklab();
        for (fill, share) in [
            ("secondary button", BUTTON_SECONDARY),
            ("secondary button hovered", BUTTON_SECONDARY_HOVER),
        ] {
            let fill_colour = text.mix(surface, share);
            pairs.push(("text", text, fill, fill_colour, secondary, "a button label"));
        }
        pairs.push((
            "text-muted",
            self.text_muted.to_oklab(),
            "secondary button",
            text.mix(surface, BUTTON_SECONDARY),
            secondary,
            "a button label",
        ));
        let apart = [
            ("ok", self.ok, "error", self.error),
            ("diff-add", self.diff_add, "diff-del", self.diff_del),
        ];
        for vision in Vision::ALL {
            let seen = |colour: Oklab| vision.simulate(colour.to_display());
            let checked = if vision == Vision::Typical {
                pairs.len()
            } else {
                every_vision
            };
            for (fg, fg_colour, bg, bg_colour, least, role) in &pairs[..checked] {
                let ratio = contrast(seen(*fg_colour), seen(*bg_colour));
                if ratio < *least {
                    return Err(format!(
                        "--{fg} on --{bg} is {ratio:.2}:1 under {}; {role} needs {least}:1",
                        vision.as_str()
                    ));
                }
            }
            for (a, a_colour, b, b_colour) in apart {
                let d = distance(seen(a_colour.to_oklab()), seen(b_colour.to_oklab()));
                if d < 0.08 {
                    return Err(format!(
                        "--{a} and --{b} are {d:.3} apart in OKLab under {}; they need 0.08",
                        vision.as_str()
                    ));
                }
            }
        }
        // The danger button's label: body text or the page, whichever reads
        // better on `--error` (compile.rs, `ModeColours`).
        let error = self.error.to_linear();
        let ratio =
            contrast(self.text.to_linear(), error).max(contrast(self.page.to_linear(), error));
        if ratio < secondary {
            return Err(format!(
                "neither --text nor --page reaches {secondary}:1 on --error; the best is \
                 {ratio:.2}:1"
            ));
        }
        accent::check(self, self.accent).map(drop)
    }
}

/// The step between `fail`, where `passes` does not hold, and `pass`, where
/// it does, nearest `fail` at which it holds, found by halving; `pass` when
/// none nearer does.
fn nearest_passing(mut fail: i32, mut pass: i32, passes: impl Fn(i32) -> bool) -> i32 {
    while (pass - fail).abs() > 1 {
        let middle = fail + (pass - fail) / 2;
        if passes(middle) {
            pass = middle;
        } else {
            fail = middle;
        }
    }
    pass
}

/// A palette a theme offers, its token sets checked.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Palette {
    pub id: String,
    pub name: String,
    pub light: Tokens,
    pub dark: Tokens,
}

impl Palette {
    /// The token set for `mode`.
    pub fn tokens(&self, mode: Mode) -> &Tokens {
        match mode {
            Mode::Light => &self.light,
            Mode::Dark => &self.dark,
        }
    }

    /// Every rule, in both modes.
    pub fn check(&self) -> Result<(), String> {
        for mode in Mode::ALL {
            self.tokens(mode)
                .check(mode)
                .map_err(|e| format!("palette {}, {}: {e}", self.id, mode.as_str()))?;
        }
        Ok(())
    }
}

/// A `[[palettes]]` table as written. Its token sets are read only by
/// [`ManifestPalette::check`], so a palette missing one refuses its theme
/// with a reason instead of failing to parse.
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestPalette {
    pub id: String,
    pub name: String,
    #[serde(default)]
    light: Option<toml::Value>,
    #[serde(default)]
    dark: Option<toml::Value>,
}

impl ManifestPalette {
    /// The palette, its tokens parsed into numbers and every rule passed.
    pub fn check(self) -> Result<Palette, String> {
        let id = self.id;
        let tokens = |set: Option<toml::Value>, mode: Mode| -> Result<Tokens, String> {
            set.ok_or_else(|| format!("palette {id} has no {} token set", mode.as_str()))?
                .try_into()
                .map_err(|e| format!("palette {id}, {}: {e}", mode.as_str()))
        };
        let palette = Palette {
            light: tokens(self.light, Mode::Light)?,
            dark: tokens(self.dark, Mode::Dark)?,
            id,
            name: self.name,
        };
        palette.check()?;
        Ok(palette)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod tests {
    use super::*;
    use crate::theme::colour::{Vision, apca_lc, contrast};

    const HARBOUR: &str = include_str!("../../tests/fixtures/bg27b_themes/harbour/theme.toml");
    const COVE: &str = include_str!("../../tests/fixtures/bg27b_themes/cove/theme.toml");

    /// Harbour's `[[palettes]]` tables, for a test manifest.
    pub(crate) fn harbour_palettes_toml() -> String {
        let mut manifest: toml::Table = toml::from_str(HARBOUR).unwrap();
        manifest.retain(|key, _| key == "palettes");
        toml::to_string(&manifest).unwrap()
    }

    fn parse_palettes(manifest: &str) -> Vec<Result<Palette, String>> {
        #[derive(serde::Deserialize)]
        struct Manifest {
            palettes: Vec<ManifestPalette>,
        }
        let manifest: Manifest = toml::from_str(manifest).unwrap();
        manifest
            .palettes
            .into_iter()
            .map(ManifestPalette::check)
            .collect()
    }

    /// Harbour's `bonaccia` and `burrasca`, then Cove's `secca`.
    pub(crate) fn fixtures() -> Vec<Palette> {
        [HARBOUR, COVE]
            .into_iter()
            .flat_map(parse_palettes)
            .map(Result::unwrap)
            .collect()
    }

    /// Every palette a theme in the repository declares: the test fixtures',
    /// the browser checks' and any shipped theme's.
    pub(crate) fn repository_palettes() -> Vec<Palette> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut roots = vec![root.join("../../themes")];
        roots.extend(
            std::fs::read_dir(root.join("tests/fixtures"))
                .unwrap()
                .map(|e| e.unwrap().path()),
        );
        // The browser checks' fixture themes, `<run>/themes` each.
        roots.extend(
            std::fs::read_dir(root.join("../../tests/admin-a11y/fixtures"))
                .unwrap()
                .map(|e| e.unwrap().path().join("themes"))
                .filter(|themes| themes.is_dir()),
        );
        let (themes, refused) = crate::theme::registry::discover_with_refusals(&roots);
        assert!(
            refused
                .iter()
                .all(|(_, reason)| !reason.starts_with("palette ")),
            "{refused:?}"
        );
        let mut palettes = crate::theme::settings::ThemeSchema::default().palettes;
        for palette in themes.into_iter().flat_map(|t| t.schema.palettes) {
            if !palettes.contains(&palette) {
                palettes.push(palette);
            }
        }
        assert!(palettes.len() >= 3, "the fixtures at least");
        palettes
    }

    #[test]
    fn every_fixture_palette_passes_and_reports_body_text_apca() {
        for palette in repository_palettes() {
            palette.check().unwrap();
            for mode in Mode::ALL {
                let t = palette.tokens(mode);
                println!(
                    "{} {}: body text APCA Lc {:.1} on --page, {:.1} on --surface",
                    palette.id,
                    mode.as_str(),
                    apca_lc(t.text.to_linear(), t.page.to_linear()),
                    apca_lc(t.text.to_linear(), t.surface.to_linear()),
                );
            }
        }
    }

    fn oklch(l: f64, c: f64, h: f64) -> Oklch {
        Oklch { l, c, h }
    }

    #[test]
    fn a_palette_breaking_a_rule_is_refused_naming_it() {
        type Break = fn(&mut Tokens);
        let cases: &[(Mode, Break, &str)] = &[
            (
                Mode::Light,
                |t| t.accent = oklch(0.6, 0.35, 150.0),
                "--accent oklch(0.6 0.35 150) is outside the sRGB gamut",
            ),
            (
                Mode::Light,
                |t| t.surface_header = oklch(0.6, 0.03, 230.0),
                "light mode needs every surface at 0.5 or more",
            ),
            (
                Mode::Dark,
                |t| t.surface_code = oklch(0.5, 0.01, 250.0),
                "dark mode needs every surface at 0.05 or less",
            ),
            (
                Mode::Dark,
                |t| t.page = oklch(0.17, 0.01, 240.0),
                "--page lightness 0.170 is under 0.18",
            ),
            (
                Mode::Dark,
                |t| t.text = oklch(0.96, 0.01, 230.0),
                "--text lightness 0.960 is over 0.95",
            ),
            (
                Mode::Dark,
                |t| (t.page, t.text) = (oklch(0.18, 0.0, 0.0), oklch(0.95, 0.0, 0.0)),
                "body text needs 7:1 to 15:1 in dark mode",
            ),
            (Mode::Dark, |t| t.text = oklch(0.78, 0.01, 230.0), "APCA"),
            (
                Mode::Light,
                |t| t.text = oklch(0.5, 0.02, 240.0),
                "body text needs 7:1",
            ),
            (
                Mode::Light,
                |t| t.text_muted = oklch(0.6, 0.02, 240.0),
                "--text-muted on --page",
            ),
            (
                Mode::Dark,
                |t| t.text_faint = oklch(0.6, 0.02, 235.0),
                "--text-faint on --surface",
            ),
            (
                Mode::Light,
                |t| t.diff_del = oklch(0.7, 0.06, 20.0),
                "--text on --diff-del",
            ),
            (
                Mode::Light,
                |t| t.ok = oklch(0.51, 0.18, 27.0),
                "--ok and --error are",
            ),
            (
                Mode::Dark,
                |t| t.diff_add = t.diff_del,
                "--diff-add and --diff-del are",
            ),
            (
                Mode::Light,
                |t| t.error = oklch(0.6, 0.19, 27.0),
                "--error on --page is 4.",
            ),
            (
                Mode::Light,
                |t| t.warn = oklch(0.55, 0.11, 70.0),
                "state text needs 4.5:1",
            ),
            (
                Mode::Light,
                |t| t.surface_header = oklch(0.8, 0.03, 230.0),
                "--text-muted on --surface-header",
            ),
            (
                Mode::Light,
                |t| t.accent = oklch(0.7, 0.1, 235.0),
                "--accent on --page",
            ),
        ];
        let base = fixtures().remove(0);
        for (mode, breaks, rule) in cases {
            let mut palette = base.clone();
            breaks(match mode {
                Mode::Light => &mut palette.light,
                Mode::Dark => &mut palette.dark,
            });
            let reason = palette.check().unwrap_err();
            assert!(
                reason.starts_with(&format!("palette bonaccia, {}: ", mode.as_str()))
                    && reason.contains(rule),
                "{rule}: {reason}"
            );
        }
    }

    #[test]
    fn a_palette_missing_a_token_or_not_written_in_oklch_is_refused() {
        let fixture = harbour_palettes_toml();
        for (from, to, reason) in [
            ("text-faint = ", "# ", "missing field `text-faint`"),
            ("text = \"oklch(0.26", "text = \"oklch(26%", "oklch(L C H)"),
            ("surface = ", "surfaces = ", "unknown field `surfaces`"),
            (
                "[palettes.dark]",
                "[palettes.night]",
                "has no dark token set",
            ),
        ] {
            assert!(fixture.contains(from), "{from}");
            let refused = parse_palettes(&fixture.replacen(from, to, 1)).remove(0);
            let refused = refused.unwrap_err();
            assert!(refused.starts_with("palette bonaccia"), "{refused}");
            assert!(refused.contains(reason), "{reason}: {refused}");
        }
    }

    /// Body text is held to 7:1 in every simulation, not only for typical
    /// vision: this blue passes on the red diff tint until protanopia
    /// darkens the tint.
    #[test]
    fn body_text_is_checked_in_every_simulation() {
        let mut palette = fixtures().remove(0);
        palette.light.text = oklch(0.32, 0.18, 270.0);
        let (text, tint) = (
            palette.light.text.to_linear(),
            palette.light.diff_del.to_linear(),
        );
        let typical = contrast(text, tint);
        let protan = contrast(
            Vision::Protanopia.simulate(text),
            Vision::Protanopia.simulate(tint),
        );
        assert!(typical >= 7.0 && protan < 7.0, "{typical} {protan}");
        let reason = palette.check().unwrap_err();
        assert!(
            reason.contains("--text on --diff-del") && reason.contains("under protanopia"),
            "{reason}"
        );
    }
}
