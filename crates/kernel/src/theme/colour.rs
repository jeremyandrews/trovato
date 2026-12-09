#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn srgb(hex: u32) -> Rgb {
        [16, 8, 0].map(|shift| linear_from_srgb(f64::from((hex >> shift) & 0xff) / 255.0))
    }

    fn assert_close(actual: &[f64], expected: &[f64], tolerance: f64, what: &str) {
        for (a, e) in actual.iter().zip(expected) {
            assert!(
                (a - e).abs() <= tolerance,
                "{what}: {actual:?} vs {expected:?}"
            );
        }
    }

    /// Ottosson, "A perceptual color space for image processing" (2020),
    /// XYZ (D65) to OKLab, printed to three decimals. XYZ reaches linear
    /// sRGB through the IEC 61966-2-1 matrix.
    #[test]
    fn oklab_matches_ottossons_reference_pairs() {
        const SRGB_FROM_XYZ: [[f64; 3]; 3] = [
            [3.2406, -1.5372, -0.4986],
            [-0.9689, 1.8758, 0.0415],
            [0.0557, -0.2040, 1.0570],
        ];
        for (xyz, lab) in [
            ([0.950, 1.000, 1.089], [1.000, 0.000, 0.000]),
            ([1.000, 0.000, 0.000], [0.450, 1.236, -0.019]),
            ([0.000, 1.000, 0.000], [0.922, -0.671, 0.263]),
            ([0.000, 0.000, 1.000], [0.153, -1.415, -0.449]),
        ] {
            let Oklab { l, a, b } = Oklab::from_linear(mul(&SRGB_FROM_XYZ, xyz));
            assert_close(&[l, a, b], &lab, 0.002, &format!("XYZ {xyz:?}"));
        }
    }

    #[test]
    fn oklch_round_trips_through_linear_srgb() {
        for hex in [
            0x000000, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0x336699, 0xc0ffee,
        ] {
            let rgb = srgb(hex);
            let back = Oklch::from_linear(rgb).to_linear();
            assert_close(&back, &rgb, 1e-9, &format!("{hex:06x}"));
        }
    }

    /// WCAG 2 relative luminance and contrast ratio; the grey pairs are the
    /// ones WebAIM's contrast checker publishes.
    #[test]
    fn wcag_contrast_matches_known_pairs() {
        assert_close(
            &[luminance(srgb(0xffffff)), luminance(srgb(0))],
            &[1.0, 0.0],
            1e-12,
            "",
        );
        for (a, b, ratio, tolerance) in [
            (0xffffff, 0x000000, 21.0, 1e-9),
            (0x767676, 0xffffff, 4.54, 0.005),
            (0x777777, 0xffffff, 4.48, 0.005),
        ] {
            let found = contrast(srgb(a), srgb(b));
            assert_close(
                &[found],
                &[ratio],
                tolerance,
                &format!("{a:06x} on {b:06x}"),
            );
            assert_eq!(found, contrast(srgb(b), srgb(a)), "symmetric");
        }
    }

    /// "Test Values for APCA W3 using the G series constants",
    /// github.com/Myndex/SAPC-APCA, documentation/README.md (text, then
    /// background), the same values apca-w3's test/index.js expects.
    #[test]
    fn apca_matches_published_pairs() {
        for (text, background, lc) in [
            (0x888888, 0xffffff, 63.056469930209424),
            (0xffffff, 0x888888, -68.54146436644962),
            (0x000000, 0xaaaaaa, 58.146262578561334),
            (0xaaaaaa, 0x000000, -56.24113336839742),
            (0x112233, 0xddeeff, 91.66830811481631),
            (0xddeeff, 0x112233, -93.06770049484275),
            (0x112233, 0x444444, 8.32326136957393),
            (0x444444, 0x112233, -7.526878460278154),
        ] {
            let found = apca_lc(srgb(text), srgb(background));
            assert_close(
                &[found],
                &[lc],
                1e-9,
                &format!("{text:06x} on {background:06x}"),
            );
        }
    }

    /// Each simulation against DaltonLens-Python 0.1.5 (`Simulator_Machado2009`
    /// and `Simulator_Brettel1997` with their defaults, severity 1.0, on
    /// linear RGB), one colour on each side of Brettel's separation plane.
    #[test]
    fn simulations_match_their_reference_implementation() {
        for (vision, input, expected) in [
            (
                Vision::Protanopia,
                [0.6, 0.2, 0.1],
                [0.2814, 0.23588, 0.09325],
            ),
            (
                Vision::Protanopia,
                [0.2, 0.5, 0.1],
                [0.53626, 0.42596, 0.08037],
            ),
            (
                Vision::Deuteranopia,
                [0.6, 0.2, 0.1],
                [0.36973, 0.30729, 0.09838],
            ),
            (
                Vision::Deuteranopia,
                [0.2, 0.5, 0.1],
                [0.48099, 0.39701, 0.11599],
            ),
            (
                Vision::Tritanopia,
                [0.6, 0.2, 0.1],
                [0.72009, 0.15388, 0.1715],
            ),
            (
                Vision::Tritanopia,
                [0.2, 0.5, 0.1],
                [0.19485, 0.46448, 0.37702],
            ),
            (
                Vision::TritanopiaBrettel,
                [0.6, 0.2, 0.1],
                [0.62104, 0.18166, 0.21974],
            ),
            (
                Vision::TritanopiaBrettel,
                [0.2, 0.5, 0.1],
                [0.27333, 0.43607, 0.51738],
            ),
        ] {
            let found = vision.simulate(input);
            assert_close(&found, &expected, 1e-5, &format!("{vision:?} {input:?}"));
        }
    }

    #[test]
    fn achromatopsia_keeps_luminance_only() {
        let rgb = srgb(0x2a9d8f);
        let grey = Vision::Achromatopsia.simulate(rgb);
        assert_close(&grey, &[luminance(rgb); 3], 1e-12, "grey of its luminance");
        assert_eq!(Vision::Typical.simulate(rgb), rgb);
    }

    #[test]
    fn only_oklch_with_numbers_in_range_parses() {
        assert_eq!(
            Oklch::parse("oklch(0.98 0.01 230)"),
            Some(Oklch {
                l: 0.98,
                c: 0.01,
                h: 230.0
            })
        );
        assert_eq!(
            Oklch::parse(" oklch( 0 0.4 360 ) "),
            Some(Oklch {
                l: 0.0,
                c: 0.4,
                h: 360.0
            })
        );
        for bad in [
            "#ffffff",
            "oklch(0.5 0.1)",
            "oklch(0.5 0.1 20 / 0.5)",
            "oklch(50% 0.1 20)",
            "oklch(1.1 0.1 20)",
            "oklch(0.5 0.5 20)",
            "oklch(0.5 0.1 361)",
            "oklch(0.5 -0.1 20)",
            "oklch(NaN 0.1 20)",
            "oklch(0.5 0.1 inf)",
            "oklch(0.5 0.1 2e1)",
            "oklch(0.5,0.1,20)",
            "OKLCH(0.5 0.1 20)",
            "oklch(0.5 0.1 20) red",
        ] {
            assert_eq!(Oklch::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn chroma_drops_only_until_the_colour_is_in_gamut() {
        let wide = Oklch {
            l: 0.9,
            c: 0.3,
            h: 264.0,
        };
        assert!(!wide.in_gamut());
        let fitted = wide.fit_gamut();
        assert!(fitted.in_gamut());
        assert_eq!((fitted.l, fitted.h), (wide.l, wide.h));
        assert!(fitted.c < wide.c);
        assert!(
            !Oklch {
                c: fitted.c + 0.001,
                ..fitted
            }
            .in_gamut(),
            "as much chroma as fits"
        );
        let inside = Oklch {
            l: 0.5,
            c: 0.05,
            h: 30.0,
        };
        assert_eq!(inside.fit_gamut(), inside);
    }
}
