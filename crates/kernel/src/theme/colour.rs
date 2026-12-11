//! Colour math for palettes (themes part (d), `docs/design/themes.md`,
//! "Colour and contrast (part (d))"): OKLCH and OKLab, linear and encoded
//! sRGB, WCAG 2 contrast, APCA lightness contrast, OKLab distance and the
//! colour vision simulations the palette rules run in.
//!
//! Numbers in, numbers out. The one string read here is a token value
//! written `oklch(L C H)`, parsed into numbers before anything else sees it.

use serde::{Deserialize, Serialize, de};

/// Linear sRGB, each channel 0 to 1 when in gamut.
pub type Rgb = [f64; 3];

/// How far past 0 or 1 a channel may fall and still count as in gamut, so a
/// colour read from `#rrggbb` stays in gamut after a round trip.
const GAMUT_EPSILON: f64 = 1e-6;

fn mul(m: &[[f64; 3]; 3], v: Rgb) -> Rgb {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// The sRGB transfer function (IEC 61966-2-1).
pub fn linear_from_srgb(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The inverse of [`linear_from_srgb`].
pub fn srgb_from_linear(c: f64) -> f64 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

// Björn Ottosson, "A perceptual color space for image processing" (2020,
// matrices as updated 2021-01-25), https://bottosson.github.io/posts/oklab/
const LMS_FROM_LINEAR: [[f64; 3]; 3] = [
    [0.412_221_470_8, 0.536_332_536_3, 0.051_445_992_9],
    [0.211_903_498_2, 0.680_699_545_1, 0.107_396_956_6],
    [0.088_302_461_9, 0.281_718_837_6, 0.629_978_700_5],
];
const OKLAB_FROM_LMS: [[f64; 3]; 3] = [
    [0.210_454_255_3, 0.793_617_785_0, -0.004_072_046_8],
    [1.977_998_495_1, -2.428_592_205_0, 0.450_593_709_9],
    [0.025_904_037_1, 0.782_771_766_2, -0.808_675_766_0],
];
const LMS_FROM_OKLAB: [[f64; 3]; 3] = [
    [1.0, 0.396_337_777_4, 0.215_803_757_3],
    [1.0, -0.105_561_345_8, -0.063_854_172_8],
    [1.0, -0.089_484_177_5, -1.291_485_548_0],
];
const LINEAR_FROM_LMS: [[f64; 3]; 3] = [
    [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
    [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
    [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701_0],
];

/// A colour in OKLab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

impl Oklab {
    /// From linear sRGB, in gamut or not.
    pub fn from_linear(rgb: Rgb) -> Self {
        let [l, a, b] = mul(&OKLAB_FROM_LMS, mul(&LMS_FROM_LINEAR, rgb).map(f64::cbrt));
        Self { l, a, b }
    }

    /// Unclipped: a colour outside the gamut has a channel outside 0 to 1.
    pub fn to_linear(self) -> Rgb {
        let lms = mul(&LMS_FROM_OKLAB, [self.l, self.a, self.b]).map(|c| c * c * c);
        mul(&LINEAR_FROM_LMS, lms)
    }

    /// `share` of this colour and the rest of `other`, as CSS
    /// `color-mix(in oklab, this <share>, other)` mixes them.
    pub fn mix(self, other: Self, share: f64) -> Self {
        let rest = 1.0 - share;
        Self {
            l: self.l * share + other.l * rest,
            a: self.a * share + other.a * rest,
            b: self.b * share + other.b * rest,
        }
    }

    /// Clipped into 0 to 1, as a display shows it.
    pub fn to_display(self) -> Rgb {
        self.to_linear().map(|c| c.clamp(0.0, 1.0))
    }
}

/// A colour in OKLCH: lightness 0 to 1, chroma, hue in degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Oklch {
    pub l: f64,
    pub c: f64,
    pub h: f64,
}

impl Oklch {
    /// The most chroma a token may be written with; past it nothing is in
    /// the sRGB gamut.
    pub const MAX_CHROMA: f64 = 0.4;

    /// The decimal places [`Self::parse`] keeps.
    pub const DECIMALS: u32 = 4;

    /// `oklch(L C H)` in plain decimals: `L` 0 to 1, `C` 0 to
    /// [`Self::MAX_CHROMA`], `H` 0 to 360. Anything else is `None`. Each
    /// number is kept to [`Self::DECIMALS`] places, so however many digits
    /// a theme writes, a compiled sheet writes at most that many and every
    /// check runs on the colour the sheet holds.
    pub fn parse(value: &str) -> Option<Self> {
        let inner = value.trim().strip_prefix("oklch(")?.strip_suffix(')')?;
        let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
        let mut numbers = inner.split_whitespace().map(|n| {
            let (whole, fraction) = n.split_once('.').unwrap_or((n, "0"));
            (digits(whole) && digits(fraction))
                .then(|| n.parse::<f64>().ok())
                .flatten()
        });
        let (Some(Some(l)), Some(Some(c)), Some(Some(h)), None) = (
            numbers.next(),
            numbers.next(),
            numbers.next(),
            numbers.next(),
        ) else {
            return None;
        };
        let scale = f64::from(10_u32.pow(Self::DECIMALS));
        let round = |n: f64| (n * scale).round() / scale;
        let (l, c, h) = (round(l), round(c), round(h));
        (l <= 1.0 && c <= Self::MAX_CHROMA && h <= 360.0).then_some(Self { l, c, h })
    }

    /// From linear sRGB, hue 0 to 360.
    pub fn from_linear(rgb: Rgb) -> Self {
        let Oklab { l, a, b } = Oklab::from_linear(rgb);
        Self {
            l,
            c: a.hypot(b),
            h: b.atan2(a).to_degrees().rem_euclid(360.0),
        }
    }

    /// The same colour in OKLab.
    pub fn to_oklab(self) -> Oklab {
        let (sin, cos) = self.h.to_radians().sin_cos();
        Oklab {
            l: self.l,
            a: self.c * cos,
            b: self.c * sin,
        }
    }

    /// Clipped into 0 to 1, as a display shows it.
    pub fn to_linear(self) -> Rgb {
        self.to_oklab().to_display()
    }

    /// Whether sRGB can show it.
    pub fn in_gamut(self) -> bool {
        self.to_oklab()
            .to_linear()
            .iter()
            .all(|c| (-GAMUT_EPSILON..=1.0 + GAMUT_EPSILON).contains(c))
    }

    /// The same lightness and hue with the most chroma, up to this one's,
    /// that is in gamut.
    pub fn fit_gamut(self) -> Self {
        if self.in_gamut() {
            return self;
        }
        let (mut inside, mut outside) = (0.0, self.c);
        while outside - inside > 1e-5 {
            let c = (inside + outside) / 2.0;
            if (Self { c, ..self }).in_gamut() {
                inside = c;
            } else {
                outside = c;
            }
        }
        Self { c: inside, ..self }
    }
}

/// Read from its `theme.toml` form, `oklch(L C H)`.
impl<'de> Deserialize<'de> for Oklch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| {
            de::Error::invalid_value(
                de::Unexpected::Str(&value),
                &"oklch(L C H) in plain decimals, L 0 to 1, C 0 to 0.4, H 0 to 360",
            )
        })
    }
}

/// WCAG 2 relative luminance.
pub fn luminance(rgb: Rgb) -> f64 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// WCAG 2 contrast ratio, 1 to 21, whichever colour is lighter.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    luminance_ratio(luminance(a), luminance(b))
}

/// [`contrast`] of two relative luminances.
pub fn luminance_ratio(a: f64, b: f64) -> f64 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// APCA lightness contrast Lc of `text` on `background`: positive for dark
/// text on a light background, negative for the reverse.
///
/// APCA W3 0.0.98G-4g (the SA98G constants), Myndex,
/// <https://github.com/Myndex/apca-w3/blob/master/src/apca-w3.js>. Its
/// luminance is its own: a plain 2.4 power of the encoded channels.
pub fn apca_lc(text: Rgb, background: Rgb) -> f64 {
    let y = |rgb: Rgb| {
        let [r, g, b] = rgb.map(|c| srgb_from_linear(c.clamp(0.0, 1.0)).powf(2.4));
        let y = 0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b;
        if y < 0.022 {
            y + (0.022 - y).powf(1.414)
        } else {
            y
        }
    };
    let (text, background) = (y(text), y(background));
    if (background - text).abs() < 0.0005 {
        return 0.0;
    }
    let lc = if background > text {
        let sapc = (background.powf(0.56) - text.powf(0.57)) * 1.14;
        if sapc < 0.1 { 0.0 } else { sapc - 0.027 }
    } else {
        let sapc = (background.powf(0.65) - text.powf(0.62)) * 1.14;
        if sapc > -0.1 { 0.0 } else { sapc + 0.027 }
    };
    lc * 100.0
}

/// Euclidean distance in OKLab.
pub fn distance(a: Rgb, b: Rgb) -> f64 {
    let (a, b) = (Oklab::from_linear(a), Oklab::from_linear(b));
    ((a.l - b.l).powi(2) + (a.a - b.a).powi(2) + (a.b - b.b).powi(2)).sqrt()
}

// Machado, Oliveira and Fernandes, "A Physiologically-based Model for
// Simulation of Color Vision Deficiency" (IEEE TVCG 2009), Table 1 at
// severity 1.0, https://www.inf.ufrgs.br/~oliveira/pubs_files/CVD_Simulation/CVD_Simulation.html
const MACHADO_PROTANOPIA: [[f64; 3]; 3] = [
    [0.152_286, 1.052_583, -0.204_868],
    [0.114_503, 0.786_281, 0.099_216],
    [-0.003_882, -0.048_116, 1.051_998],
];
const MACHADO_DEUTERANOPIA: [[f64; 3]; 3] = [
    [0.367_322, 0.860_646, -0.227_968],
    [0.280_085, 0.672_501, 0.047_413],
    [-0.011_820, 0.042_940, 0.968_881],
];
const MACHADO_TRITANOPIA: [[f64; 3]; 3] = [
    [1.255_528, -0.076_749, -0.178_779],
    [-0.078_411, 0.930_809, 0.147_602],
    [0.004_733, 0.691_367, 0.303_900],
];

// Brettel, Viénot and Mollon, "Computerized simulation of color appearance
// for dichromats" (JOSA A 1997), tritanopia: two half planes through white
// anchored at 485 nm and 660 nm, chosen by the side of the separation plane.
// Folded into linear RGB as libDaltonLens does, from DaltonLens-Python
// 0.1.5's `Simulator_Brettel1997` defaults (sRGB Smith and Pokorny 1975 cone
// fundamentals, sRGB white as neutral), https://github.com/DaltonLens
const BRETTEL_TRITANOPIA_POSITIVE: [[f64; 3]; 3] = [
    [1.013_541_62, 0.142_682_31, -0.156_223_93],
    [-0.011_805_36, 0.875_611_83, 0.136_193_53],
    [0.077_072_53, 0.812_080_91, 0.110_846_55],
];
const BRETTEL_TRITANOPIA_NEGATIVE: [[f64; 3]; 3] = [
    [0.933_369_76, 0.199_990_05, -0.133_359_81],
    [0.058_087_18, 0.825_651_86, 0.116_260_96],
    [-0.379_228_11, 1.138_249_73, 0.240_978_38],
];
const BRETTEL_TRITANOPIA_SEPARATION: Rgb = [0.039_600_95, -0.028_307_20, -0.011_293_75];

/// A way of seeing colour the palette rules are checked in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vision {
    Typical,
    /// Machado 2009, severity 1.0.
    Protanopia,
    /// Machado 2009, severity 1.0.
    Deuteranopia,
    /// Machado 2009, severity 1.0; the weakest of its three, so tritanopia
    /// is also checked with Brettel 1997.
    Tritanopia,
    TritanopiaBrettel,
    /// Luminance only.
    Achromatopsia,
}

impl Vision {
    /// Every vision, typical first.
    pub const ALL: [Self; 6] = [
        Self::Typical,
        Self::Protanopia,
        Self::Deuteranopia,
        Self::Tritanopia,
        Self::TritanopiaBrettel,
        Self::Achromatopsia,
    ];

    /// How a refusal names it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Typical => "typical vision",
            Self::Protanopia => "protanopia",
            Self::Deuteranopia => "deuteranopia",
            Self::Tritanopia => "tritanopia (Machado)",
            Self::TritanopiaBrettel => "tritanopia (Brettel)",
            Self::Achromatopsia => "achromatopsia",
        }
    }

    /// How `rgb` looks, clipped into 0 to 1.
    pub fn simulate(self, rgb: Rgb) -> Rgb {
        let seen = match self {
            Self::Typical => return rgb,
            Self::Protanopia => mul(&MACHADO_PROTANOPIA, rgb),
            Self::Deuteranopia => mul(&MACHADO_DEUTERANOPIA, rgb),
            Self::Tritanopia => mul(&MACHADO_TRITANOPIA, rgb),
            Self::TritanopiaBrettel => {
                let side: f64 = (0..3)
                    .map(|i| rgb[i] * BRETTEL_TRITANOPIA_SEPARATION[i])
                    .sum();
                if side >= 0.0 {
                    mul(&BRETTEL_TRITANOPIA_POSITIVE, rgb)
                } else {
                    mul(&BRETTEL_TRITANOPIA_NEGATIVE, rgb)
                }
            }
            Self::Achromatopsia => return [luminance(rgb); 3],
        };
        seen.map(|c| c.clamp(0.0, 1.0))
    }
}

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
            assert_close(&back, &rgb, 1e-6, &format!("{hex:06x}"));
        }
    }

    /// WCAG 2 relative luminance (the primaries carry its coefficients)
    /// and contrast ratio; the grey pairs are the ones WebAIM's contrast
    /// checker publishes.
    #[test]
    fn wcag_contrast_matches_known_pairs() {
        let primaries = [0xffffff, 0x000000, 0xff0000, 0x00ff00, 0x0000ff];
        assert_close(
            &primaries.map(|hex| luminance(srgb(hex))),
            &[1.0, 0.0, 0.2126, 0.7152, 0.0722],
            1e-12,
            "luminance",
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
        // Red's WCAG luminance, in every channel.
        let rgb = srgb(0xff0000);
        let grey = Vision::Achromatopsia.simulate(rgb);
        assert_close(&grey, &[0.2126; 3], 1e-12, "grey of its luminance");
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
            "oklch(1. 0.1 20)",
            "oklch(0.5 .1 20)",
            "oklch(0..5 0.1 20)",
            "oklch(0.5,0.1,20)",
            "OKLCH(0.5 0.1 20)",
            "oklch(0.5 0.1 20) red",
        ] {
            assert_eq!(Oklch::parse(bad), None, "{bad}");
        }
    }

    /// However many digits a token is written with, it keeps four places,
    /// so a sheet writes each number in a few characters.
    #[test]
    fn a_token_keeps_four_decimal_places() {
        let tiny = format!("oklch(0.98 0.{}1 80.123456789)", "0".repeat(300));
        let parsed = Oklch::parse(&tiny).unwrap();
        assert_eq!(
            parsed,
            Oklch {
                l: 0.98,
                c: 0.0,
                h: 80.1235
            }
        );
        assert_eq!(
            Oklch::parse("oklch(0.47312 0.10004 235.00006)"),
            Some(Oklch {
                l: 0.4731,
                c: 0.1,
                h: 235.0001
            })
        );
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
