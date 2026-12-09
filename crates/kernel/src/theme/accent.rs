#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::theme::colour::{Vision, contrast, srgb_from_linear};
    use crate::theme::palette::tests::{fixtures, repository_palettes};

    /// The 24 inputs: every 15 degrees of OKLCH hue, as vivid as the gamut
    /// allows at a mid lightness, written as an owner would write them.
    fn hue_wheel() -> Vec<String> {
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
                            assert!(ratio >= 4.5 && ratio >= 3.0, "{vision:?} {ratio}: {at}");
                        }
                        let ratio = contrast(seen(on_accent), seen(got.accent));
                        assert!(ratio >= 4.5, "--on-accent {vision:?} {ratio}: {at}");
                    }
                    if got.moved {
                        let closer = got.accent.l + STEP * (wanted.l - got.accent.l).signum();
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
        assert!(!adjusted.light.moved);
        let reason = adjusted.light.fallback.unwrap();
        assert!(reason.contains("no lightness"), "{reason}");
        assert_eq!(adjusted.dark.fallback, None, "each mode on its own");
    }
}
