//! An owner's own palette (`docs/design/themes.md`, "An owner's own
//! palette"): the fifteen tokens of both modes derived from three light mode
//! colours, page, text and accent, and held to every rule a theme's palette
//! meets ([`Palette::check`]).
//!
//! Pure functions of the three colours: what is stored is the owner's
//! `#rrggbb` input, and the palette is derived again wherever it is needed.
//! When the colours as given cannot pass, the page is lightened, the text
//! darkened, or both, lightness only, to the nearest values that pass; with
//! none, the colours are refused with the reason.

use super::accent::{self, from_hex};
use super::colour::Oklch;
use super::palette::Palette;
use super::settings::CustomPalette;

/// The derived palette's id: a space no theme palette id may hold
/// (`settings::is_palette_id`), so a derived palette is never taken for a
/// theme's.
pub const ID: &str = "own colours";
const NAME: &str = "Your own colours";

/// Where each derived token sits in one mode. Surfaces and the diff tints
/// are the page stepped in lightness (`(step, chroma)` for a tint, at its
/// state hue); muted text, faint text and borders the share of `--text`
/// mixed with `--page` in OKLab; the state colours a fixed lightness and
/// chroma at their hue.
struct Steps {
    surface: f64,
    surface_quote: f64,
    surface_code: f64,
    surface_header: f64,
    text_muted: f64,
    text_faint: f64,
    border: f64,
    ok: (f64, f64),
    warn: (f64, f64),
    error: (f64, f64),
    diff_add: (f64, f64),
    diff_del: (f64, f64),
}

/// The step table. Every shipped theme's palettes, given their own light
/// page, text and accent, derive a passing palette with nothing moved (the
/// test below), so an ordinary owner choice passes as given.
const LIGHT: Steps = Steps {
    surface: -0.02,
    surface_quote: -0.035,
    surface_code: -0.035,
    surface_header: -0.02,
    text_muted: 0.8,
    text_faint: 0.74,
    border: 0.42,
    ok: (0.28, 0.08),
    warn: (0.45, 0.1),
    error: (0.47, 0.16),
    diff_add: (-0.01, 0.04),
    diff_del: (-0.095, 0.06),
};
const DARK: Steps = Steps {
    surface: 0.03,
    surface_quote: 0.05,
    surface_code: 0.05,
    surface_header: 0.03,
    text_muted: 0.8,
    text_faint: 0.74,
    border: 0.42,
    ok: (0.8, 0.12),
    warn: (0.66, 0.12),
    error: (0.68, 0.16),
    diff_add: (0.03, 0.04),
    diff_del: (0.15, 0.06),
};

const OK_HUE: f64 = 145.0;
const WARN_HUE: f64 = 75.0;
const ERROR_HUE: f64 = 25.0;

/// Dark mode's page and text lightness, whatever the light ones are.
const DARK_PAGE: f64 = 0.20;
const DARK_TEXT: f64 = 0.93;
/// The most of the owner's page and text chroma dark mode keeps: a dark
/// ground at full chroma reads as a colour, not a page.
const DARK_CHROMA: f64 = 0.04;

/// Under this lightness move a sentence says "slightly".
const SLIGHT: f64 = 0.1;

/// How many times the search halves a move: to within 1/4096 of the
/// nearest passing lightness.
const HALVINGS: u32 = 12;

/// An owner's palette: the tokens of both modes, and one plain sentence for
/// each colour that was moved to pass.
#[derive(Debug, Clone, PartialEq)]
pub struct Derived {
    pub palette: Palette,
    pub moved: Vec<&'static str>,
}

/// The palette `own` derives, its page lightened or its text darkened when
/// the colours as given break a rule; the reason when no lightness passes.
pub fn derive(own: &CustomPalette) -> Result<Derived, String> {
    let colour =
        |hex: &str| from_hex(hex).ok_or_else(|| format!("{hex} is not a colour written #rrggbb."));
    let (page, text) = (colour(&own.page)?, colour(&own.text)?);
    let accent = colour(&own.accent)?;
    if text.l >= page.l {
        return Err(
            "Your page colour must be lighter than your text colour: these are the \
                    light mode colours, and the dark ones are made from them."
                .to_string(),
        );
    }
    // Lightness moves as actually made: the page at most to white, the text
    // at most to black.
    let (most_lighter, most_darker) = (1.0 - page.l, text.l);
    let at = |lighter: f64, darker: f64| {
        palette(
            Oklch {
                l: page.l + lighter,
                ..page
            },
            Oklch {
                l: text.l - darker,
                ..text
            },
            &own.accent,
        )
    };
    // The share of `range` nearest 0 at which `passes`, by halving; `None`
    // when even all of it fails.
    let least = |range: f64, passes: &dyn Fn(f64) -> bool| {
        if !passes(range) {
            return None;
        }
        let (mut fail, mut pass) = (0.0, range);
        for _ in 0..HALVINGS {
            let middle = f64::midpoint(fail, pass);
            if passes(middle) {
                pass = middle;
            } else {
                fail = middle;
            }
        }
        Some(pass)
    };
    let passes = |lighter: f64, darker: f64| at(lighter, darker).is_ok();
    let (lighter, darker) = if passes(0.0, 0.0) {
        (0.0, 0.0)
    } else {
        // Darken the text, lighten the page, or both, whichever passes with
        // the least move. Both start as one share of each range, then each
        // side gives back what the other's move made unneeded.
        let both = least(1.0, &|d| passes(d * most_lighter, d * most_darker)).map(|d| {
            let lighter = d * most_lighter;
            let darker = least(d * most_darker, &|t| passes(lighter, t)).unwrap_or(d * most_darker);
            let lighter = least(lighter, &|p| passes(p, darker)).unwrap_or(lighter);
            (lighter, darker)
        });
        [
            least(most_darker, &|t| passes(0.0, t)).map(|t| (0.0, t)),
            least(most_lighter, &|p| passes(p, 0.0)).map(|p| (p, 0.0)),
            both,
        ]
        .into_iter()
        .flatten()
        .min_by(|a, b| (a.0 + a.1).total_cmp(&(b.0 + b.1)))
        .ok_or_else(|| {
            let reason = at(0.0, 0.0).err().unwrap_or_default();
            format!("No lightness of these colours keeps every text readable: {reason}")
        })?
    };
    let palette = at(lighter, darker)?;
    let mut moved = Vec::new();
    if lighter > 0.0 {
        moved.push(if lighter < SLIGHT {
            "Your page colour was lightened slightly so text stays readable."
        } else {
            "Your page colour was lightened so text stays readable."
        });
    }
    if darker > 0.0 {
        moved.push(if darker < SLIGHT {
            "Your text colour was darkened slightly so it stays readable on the page."
        } else {
            "Your text colour was darkened so it stays readable on the page."
        });
    }
    // The light accent as `accent::adjust` left it: moved only when it had to.
    let accent_move = palette.light.accent.l - accent.l;
    if palette.light.accent != accent {
        moved.push(match (accent_move < 0.0, accent_move.abs() < SLIGHT) {
            (true, true) => "Your accent colour was darkened slightly so links stay readable.",
            (true, false) => "Your accent colour was darkened so links stay readable.",
            (false, true) => "Your accent colour was lightened slightly so links stay readable.",
            (false, false) => "Your accent colour was lightened so links stay readable.",
        });
    }
    Ok(Derived { palette, moved })
}

/// Both modes from a light page and text, with the owner's accent adjusted
/// to each as an owner's accent is to a theme palette, every rule checked.
fn palette(page: Oklch, text: Oklch, accent: &str) -> Result<Palette, String> {
    let dark = |colour: Oklch, l: f64| Oklch {
        l,
        c: colour.c.min(DARK_CHROMA),
        h: colour.h,
    };
    let mut palette = Palette {
        id: ID.to_string(),
        name: NAME.to_string(),
        light: tokens(page, text, &LIGHT),
        dark: tokens(dark(page, DARK_PAGE), dark(text, DARK_TEXT), &DARK),
    };
    let adjusted = accent::adjust(&palette, Some(accent));
    for (tokens, adjusted) in [
        (&mut palette.light, adjusted.light),
        (&mut palette.dark, adjusted.dark),
    ] {
        if adjusted.fallback.is_some() {
            return Err(format!(
                "No lightness of the accent {accent} keeps links readable on every surface."
            ));
        }
        tokens.accent = adjusted.accent;
    }
    palette.check()?;
    Ok(palette)
}

/// One mode's tokens by `steps`, the accent left as the page until
/// [`palette`] adjusts the owner's to them.
fn tokens(page: Oklch, text: Oklch, steps: &Steps) -> super::palette::Tokens {
    let page = page.fit_gamut();
    let text = text.fit_gamut();
    let stepped = |step: f64| {
        Oklch {
            l: (page.l + step).clamp(0.0, 1.0),
            ..page
        }
        .fit_gamut()
    };
    let towards_page =
        |share: f64| Oklch::from_linear(text.to_oklab().mix(page.to_oklab(), share).to_linear());
    let fixed = |(l, c): (f64, f64), h: f64| Oklch { l, c, h }.fit_gamut();
    let tint = |(step, c): (f64, f64), h: f64| fixed((page.l + step, c), h);
    super::palette::Tokens {
        page,
        surface: stepped(steps.surface),
        surface_quote: stepped(steps.surface_quote),
        surface_code: stepped(steps.surface_code),
        surface_header: stepped(steps.surface_header),
        text,
        text_muted: towards_page(steps.text_muted),
        text_faint: towards_page(steps.text_faint),
        border: towards_page(steps.border),
        accent: page,
        ok: fixed(steps.ok, OK_HUE),
        warn: fixed(steps.warn, WARN_HUE),
        error: fixed(steps.error, ERROR_HUE),
        diff_add: tint(steps.diff_add, OK_HUE),
        diff_del: tint(steps.diff_del, ERROR_HUE),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::theme::colour::srgb_from_linear;
    use crate::theme::palette::{Mode, tests::repository_palettes};

    fn hex(colour: Oklch) -> String {
        let [r, g, b] = colour
            .to_linear()
            .map(|v| (srgb_from_linear(v) * 255.0).round() as u8);
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    fn own(page: &str, text: &str, accent: &str) -> CustomPalette {
        CustomPalette {
            page: page.into(),
            text: text.into(),
            accent: accent.into(),
        }
    }

    /// Every theme palette in the repository, given its own light page,
    /// text and accent, derives a palette that passes every rule in both
    /// modes with nothing moved. Prints the derivation table.
    #[test]
    fn every_theme_palettes_own_colours_derive_a_passing_palette_unmoved() {
        for theme in repository_palettes() {
            let t = &theme.light;
            let input = own(&hex(t.page), &hex(t.text), &hex(t.accent));
            let derived = derive(&input).unwrap_or_else(|e| panic!("{}: {e}", theme.id));
            derived.palette.check().unwrap();
            println!(
                "{} page {} text {} accent {}: {}",
                theme.id,
                input.page,
                input.text,
                input.accent,
                if derived.moved.is_empty() {
                    "passes".to_string()
                } else {
                    derived.moved.join(" ")
                }
            );
            assert_eq!(derived.moved, Vec::<&str>::new(), "{}", theme.id);
        }
    }

    enum Outcome {
        Given,
        Moved(&'static [&'static str]),
        Refused(&'static str),
    }

    /// Twelve owner inputs across the hue wheel: pale and saturated pages,
    /// near black and coloured text. Each passes as given, passes with
    /// what moved said in a sentence, or is refused with the reason; what
    /// passes passes every rule, so nothing failing is ever stored.
    #[test]
    fn owner_colours_pass_move_or_are_refused_with_a_reason() {
        use Outcome::*;
        const PAGE: &str = "Your page colour was lightened slightly so text stays readable.";
        const TEXT_FAR: &str = "Your text colour was darkened so it stays readable on the page.";
        const ACCENT: &str = "Your accent colour was darkened slightly so links stay readable.";
        const ACCENT_FAR: &str = "Your accent colour was darkened so links stay readable.";
        let cases: [(&str, &str, &str, Outcome); 12] = [
            ("#fff8e7", "#2b2118", "#b5451b", Moved(&[ACCENT])),
            ("#f0f7ff", "#0b1f3a", "#1d6fd1", Moved(&[ACCENT])),
            ("#f3fbf1", "#102a12", "#2e8b57", Moved(&[ACCENT])),
            ("#fff0f5", "#3a0a24", "#c2185b", Moved(&[ACCENT])),
            ("#f5f0ff", "#1e0f3c", "#6a1b9a", Given),
            ("#fffbe6", "#222222", "#f5c400", Moved(&[ACCENT_FAR])),
            ("#ffffff", "#000000", "#ff0000", Moved(&[ACCENT_FAR])),
            ("#e8f6f6", "#003b3b", "#00897b", Moved(&[ACCENT])),
            ("#ffb3c6", "#000000", "#c2185b", Moved(&[PAGE, ACCENT])),
            ("#d0d0d0", "#000000", "#0000ee", Moved(&[PAGE, ACCENT])),
            ("#ffffff", "#777777", "#3366cc", Moved(&[TEXT_FAR, ACCENT])),
            (
                "#222222",
                "#eeeeee",
                "#ffcc00",
                Refused("must be lighter than your text"),
            ),
        ];
        for (page, text, accent, outcome) in cases {
            let at = format!("{page} {text} {accent}");
            let input = own(page, text, accent);
            let stock = crate::theme::settings::ThemeSchema::default();
            let saved = crate::theme::settings::ThemeSettings::validate(
                &stock,
                &serde_json::json!({"custom_palette": input}),
            );
            let result = derive(&input);
            assert_eq!(saved.is_ok(), result.is_ok(), "{at}: {saved:?}");
            if let Ok(saved) = saved {
                assert_eq!(saved.custom_palette.as_ref(), Some(&input));
            }
            match (result, outcome) {
                (Ok(derived), Given) => {
                    assert!(derived.moved.is_empty(), "{at}: {:?}", derived.moved);
                    assert_eq!(hex(derived.palette.light.page), page, "{at}");
                    assert_eq!(hex(derived.palette.light.text), text, "{at}");
                    assert_eq!(hex(derived.palette.light.accent), accent, "{at}");
                    derived.palette.check().unwrap();
                }
                (Ok(derived), Moved(sentences)) => {
                    assert_eq!(derived.moved, sentences, "{at}");
                    derived.palette.check().unwrap();
                }
                (Err(reason), Refused(why)) => assert!(reason.contains(why), "{at}: {reason}"),
                (got, _) => panic!("{at}: {got:?}"),
            }
        }
    }

    /// A move keeps the hue and changes the lightness the right way, and
    /// dark mode keeps each hue at its fixed lightness.
    #[test]
    fn a_move_is_lightness_only_and_dark_mode_keeps_the_hues() {
        let input = own("#ffb3c6", "#000000", "#c2185b");
        let asked = (
            from_hex(&input.page).unwrap(),
            from_hex(&input.text).unwrap(),
        );
        let p = derive(&input).unwrap().palette;
        assert!(p.light.page.l > asked.0.l, "lightened");
        assert!((p.light.page.h - asked.0.h).abs() < 1e-9, "page hue kept");
        assert!((p.light.text.h - asked.1.h).abs() < 1e-9, "text hue kept");
        let dark = p.tokens(Mode::Dark);
        assert_eq!((dark.page.l, dark.text.l), (DARK_PAGE, DARK_TEXT));
        assert!((dark.page.h - asked.0.h).abs() < 1e-9);
        assert!((dark.text.h - asked.1.h).abs() < 1e-9);
    }

    #[test]
    fn the_derived_id_is_one_no_theme_palette_may_hold() {
        assert!(!crate::theme::settings::is_palette_id(ID), "{ID}");
    }

    /// A move is the least that passes: giving back a little of either the
    /// page's or the text's share fails. A mid grey page under grey text
    /// needs both moved, and by different amounts.
    #[test]
    fn a_move_gives_back_nothing_it_could() {
        for (page, text, accent) in [
            ("#666666", "#555555", "#0066cc"),
            ("#ffb3c6", "#000000", "#c2185b"),
            ("#ffffff", "#777777", "#3366cc"),
        ] {
            let input = own(page, text, accent);
            let derived = derive(&input).unwrap().palette;
            let (asked_page, asked_text) = (
                from_hex(&input.page).unwrap(),
                from_hex(&input.text).unwrap(),
            );
            let (page_l, text_l) = (derived.light.page.l, derived.light.text.l);
            let give_back = 0.01;
            let fails = |page_l: f64, text_l: f64| {
                palette(
                    Oklch {
                        l: page_l,
                        ..asked_page
                    },
                    Oklch {
                        l: text_l,
                        ..asked_text
                    },
                    accent,
                )
                .is_err()
            };
            if page_l - asked_page.l > give_back {
                assert!(
                    fails(page_l - give_back, text_l),
                    "{page}: page could move less"
                );
            }
            if asked_text.l - text_l > give_back {
                assert!(
                    fails(page_l, text_l + give_back),
                    "{page}: text could move less"
                );
            }
        }
        let grey = derive(&own("#666666", "#555555", "#0066cc"))
            .unwrap()
            .palette;
        assert!(
            grey.light.text.l > 0.1,
            "text kept off black: {:?}",
            grey.light.text
        );
    }
}
