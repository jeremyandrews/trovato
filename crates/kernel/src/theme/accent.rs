//! The owner's accent, adjusted to a palette (themes part (d),
//! `docs/design/themes.md`, "Colour and contrast (part (d))").
//!
//! The owner's `#rrggbb` is what is stored; the light and dark accents drawn
//! from it are derived wherever they are needed, never stored. Each mode
//! moves the colour's OKLCH lightness only, hue and chroma kept (chroma
//! drops only to stay in the sRGB gamut), to the lightness nearest the
//! owner's at which links reach 4.5:1 against every surface of the mode
//! (and so UI parts their 3:1), and `--on-accent`, the palette's `--text`
//! or `--page`, reaches 4.5:1 on the accent fill, in every [`Vision`]. With
//! no lightness that does, the palette's own accent is used, with the
//! reason.

use super::colour::{Oklch, Vision, linear_from_srgb, luminance, luminance_ratio as ratio};
use super::palette::{Mode, Palette, SURFACES, Tokens};
use super::settings::parse_accent;

/// The lightness step the search moves by.
pub const STEP: f64 = 0.001;

/// Links on every surface. UI parts need 3:1, which this implies.
const LINK_CONTRAST: f64 = 4.5;

/// What is drawn on an accent fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnAccent {
    Text,
    Page,
}

/// One mode's accent.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeAccent {
    pub accent: Oklch,
    pub on_accent: OnAccent,
    /// Whether the accent differs from the owner's colour.
    pub moved: bool,
    /// Why the palette's own accent is used instead of the owner's.
    pub fallback: Option<String>,
}

/// The owner's accent in each mode.
#[derive(Debug, Clone, PartialEq)]
pub struct AdjustedAccent {
    pub light: ModeAccent,
    pub dark: ModeAccent,
}

impl AdjustedAccent {
    /// The accent for `mode`.
    pub fn mode(&self, mode: Mode) -> &ModeAccent {
        match mode {
            Mode::Light => &self.light,
            Mode::Dark => &self.dark,
        }
    }
}

/// `#rrggbb`, as `ThemeSettings` stores it.
pub(crate) fn from_hex(hex: &str) -> Option<Oklch> {
    let value = u32::from_str_radix(&parse_accent(hex)?[1..], 16).ok()?;
    let rgb = [16, 8, 0].map(|shift| linear_from_srgb(f64::from((value >> shift) & 0xff) / 255.0));
    Some(Oklch::from_linear(rgb))
}

/// The luminance each [`Vision`] sees of a colour.
fn seen(colour: Oklch) -> [f64; 6] {
    Vision::ALL.map(|v| luminance(v.simulate(colour.to_linear())))
}

/// The first rule an accent breaks, as numbers: the search tries a thousand
/// lightnesses and only a palette's own accent needs the sentence.
struct Miss {
    vision: Vision,
    surface: &'static str,
    ratio: f64,
}

/// The luminance each [`Vision`] sees of a mode's surfaces and `--text`,
/// worked out once per mode rather than once per lightness tried.
struct Grounds {
    surfaces: [[f64; 5]; 6],
    text: [f64; 6],
}

impl Grounds {
    fn new(tokens: &Tokens) -> Self {
        let surfaces = tokens.surfaces().map(seen);
        Self {
            surfaces: std::array::from_fn(|v| surfaces.map(|s| s[v])),
            text: seen(tokens.text),
        }
    }

    /// `--text` or `--page`, whichever has the more contrast on `accent` in
    /// its worst vision. `--page` is a surface, so once the accent passes
    /// on every surface it passes on `--page` too.
    fn on_accent(&self, accent: &[f64; 6]) -> OnAccent {
        let least = |ground: &dyn Fn(usize) -> f64| {
            (0..6)
                .map(|v| ratio(ground(v), accent[v]))
                .fold(f64::INFINITY, f64::min)
        };
        if least(&|v| self.text[v]) >= least(&|v| self.surfaces[v][0]) {
            OnAccent::Text
        } else {
            OnAccent::Page
        }
    }

    fn check(&self, accent: Oklch) -> Result<OnAccent, Miss> {
        let seen = seen(accent);
        for (v, vision) in Vision::ALL.into_iter().enumerate() {
            for (surface, ground) in SURFACES.into_iter().zip(self.surfaces[v]) {
                let ratio = ratio(seen[v], ground);
                if ratio < LINK_CONTRAST {
                    return Err(Miss {
                        vision,
                        surface,
                        ratio,
                    });
                }
            }
        }
        Ok(self.on_accent(&seen))
    }
}

/// Whether `accent` meets every accent rule on `tokens`, and with which
/// `--on-accent`.
pub fn check(tokens: &Tokens, accent: Oklch) -> Result<OnAccent, String> {
    Grounds::new(tokens).check(accent).map_err(|miss| {
        format!(
            "--accent on --{} is {:.2}:1 under {}; links need {LINK_CONTRAST}:1",
            miss.surface,
            miss.ratio,
            miss.vision.as_str()
        )
    })
}

/// The owner's accent (`#rrggbb`; `None` or empty for the palette's own)
/// in each mode of `palette`.
pub fn adjust(palette: &Palette, input: Option<&str>) -> AdjustedAccent {
    let wanted = input
        .filter(|hex| !hex.is_empty())
        .map(|hex| (hex, from_hex(hex)));
    let in_mode = |mode: Mode| {
        let tokens = palette.tokens(mode);
        let grounds = Grounds::new(tokens);
        let own = |fallback: Option<String>| ModeAccent {
            accent: tokens.accent,
            on_accent: grounds.on_accent(&seen(tokens.accent)),
            moved: fallback.is_some(),
            fallback,
        };
        match wanted {
            None => own(None),
            Some((hex, None)) => own(Some(format!("{hex} is not a colour written #rrggbb"))),
            Some((hex, Some(wanted))) => nearest(&grounds, wanted).unwrap_or_else(|| {
                own(Some(format!(
                    "no lightness of {hex} keeps links readable on every {} surface; the \
                     palette's own accent is used",
                    mode.as_str()
                )))
            }),
        }
    };
    AdjustedAccent {
        light: in_mode(Mode::Light),
        dark: in_mode(Mode::Dark),
    }
}

/// The passing lightness nearest `wanted`'s: found a [`STEP`] at a time
/// outwards, lighter first on a tie, then narrowed by halving towards the
/// step nearer the owner's, which failed, to within [`STEP`] / 1024.
fn nearest(grounds: &Grounds, wanted: Oklch) -> Option<ModeAccent> {
    let at = |l: f64| {
        let accent = Oklch { l, ..wanted }.fit_gamut();
        grounds
            .check(accent)
            .ok()
            .map(|on_accent| (accent, on_accent))
    };
    let steps = (1.0 / STEP).round() as i32;
    let (k, (mut accent, mut on_accent)) = (0..=steps)
        .flat_map(|k| [k, -k])
        // 0 and -0 are one lightness.
        .skip(1)
        .map(|k| (k, wanted.l + f64::from(k) * STEP))
        .filter(|(_, l)| (0.0..=1.0).contains(l))
        .find_map(|(k, l)| Some((k, at(l)?)))?;
    if k != 0 {
        let mut failing = wanted.l + f64::from(k - k.signum()) * STEP;
        for _ in 0..10 {
            let middle = f64::midpoint(failing, accent.l);
            match at(middle) {
                Some(found) => (accent, on_accent) = found,
                None => failing = middle,
            }
        }
    }
    Some(ModeAccent {
        accent,
        on_accent,
        moved: accent != wanted,
        fallback: None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod tests {
    use super::*;
    use crate::theme::colour::{Vision, contrast, srgb_from_linear};
    use crate::theme::palette::tests::{fixtures, repository_palettes};

    /// The 24 inputs: every 15 degrees of OKLCH hue, as vivid as the gamut
    /// allows at a mid lightness, written as an owner would write them.
    pub(crate) fn hue_wheel() -> Vec<String> {
        (0..24)
            .map(|i| {
                let colour = Oklch {
                    l: 0.65,
                    c: 0.3,
                    h: f64::from(i) * 15.0,
                }
                .fit_gamut();
                let [r, g, b] = colour
                    .to_linear()
                    .map(|v| (srgb_from_linear(v) * 255.0).round() as u8);
                format!("#{r:02x}{g:02x}{b:02x}")
            })
            .collect()
    }

    #[test]
    fn every_hue_on_every_palette_adjusts_to_meet_every_accent_rule() {
        for palette in repository_palettes() {
            for input in hue_wheel() {
                let wanted = from_hex(&input).unwrap();
                let adjusted = adjust(&palette, Some(&input));
                for mode in Mode::ALL {
                    let t = palette.tokens(mode);
                    let got = adjusted.mode(mode);
                    let at = format!("{} {} {input}: {got:?}", palette.id, mode.as_str());
                    assert_eq!(got.fallback, None, "{at}");
                    assert_eq!(got.accent.h, wanted.h, "hue kept: {at}");
                    assert_eq!(
                        got.accent,
                        Oklch {
                            c: wanted.c,
                            ..got.accent
                        }
                        .fit_gamut(),
                        "chroma kept unless out of gamut: {at}"
                    );
                    assert_eq!(got.moved, got.accent != wanted, "{at}");
                    let on_accent = match got.on_accent {
                        OnAccent::Text => t.text,
                        OnAccent::Page => t.page,
                    };
                    for vision in Vision::ALL {
                        let seen = |c: Oklch| vision.simulate(c.to_linear());
                        for surface in t.surfaces() {
                            let ratio = contrast(seen(got.accent), seen(surface));
                            // 4.5:1 for links, so UI parts have their 3:1.
                            assert!(ratio >= 4.5, "{vision:?} {ratio}: {at}");
                        }
                        let ratio = contrast(seen(on_accent), seen(got.accent));
                        assert!(ratio >= 4.5, "--on-accent {vision:?} {ratio}: {at}");
                    }
                    if got.moved {
                        let closer =
                            got.accent.l + STEP / 1000.0 * (wanted.l - got.accent.l).signum();
                        let closer = Oklch {
                            l: closer,
                            ..wanted
                        }
                        .fit_gamut();
                        assert!(check(t, closer).is_err(), "the nearest lightness: {at}");
                    }
                }
            }
        }
    }

    #[test]
    fn no_input_is_the_palettes_own_accent() {
        for palette in fixtures() {
            for input in [None, Some("")] {
                let adjusted = adjust(&palette, input);
                for mode in Mode::ALL {
                    let got = adjusted.mode(mode);
                    assert_eq!(got.accent, palette.tokens(mode).accent);
                    assert!(!got.moved && got.fallback.is_none(), "{got:?}");
                }
            }
        }
    }

    /// No lightness reaches 4.5:1 against both a light page and a dark
    /// header. Discovery refuses such a palette (one polarity per mode), so
    /// with every palette a theme can ship an input is always reachable;
    /// the fallback is what `adjust` does should one get through.
    #[test]
    fn an_unreachable_input_falls_back_to_the_palettes_accent_with_a_reason() {
        let mut palette = fixtures().remove(0);
        palette.light.surface_header = palette.dark.surface_header;
        let adjusted = adjust(&palette, Some("#2a9d8f"));
        assert_eq!(adjusted.light.accent, palette.light.accent);
        assert!(adjusted.light.moved, "not the owner's colour");
        let reason = adjusted.light.fallback.unwrap();
        assert!(reason.contains("no lightness"), "{reason}");
        assert_eq!(adjusted.dark.fallback, None, "each mode on its own");
    }

    #[test]
    fn an_input_not_written_rrggbb_falls_back() {
        let palette = fixtures().remove(0);
        for input in ["#+0ff00", "#0ff00", "0ff000", "#0ff00g"] {
            let adjusted = adjust(&palette, Some(input));
            for mode in Mode::ALL {
                let got = adjusted.mode(mode);
                assert_eq!(got.accent, palette.tokens(mode).accent, "{input}");
                assert!(got.moved, "{input}");
                assert!(
                    got.fallback.as_deref().unwrap().contains("#rrggbb"),
                    "{input}"
                );
            }
        }
    }
}
