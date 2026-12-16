//! Plain names for colours, for the customise screen: a swatch never
//! stands for a colour by its look alone.

use super::colour::{Oklch, Rgb, distance, linear_from_srgb, srgb_from_linear};

/// The names a colour is rounded to, nearest by OKLab distance. English
/// source strings; the screen passes each through the translation function.
const NAMES: [(&str, u32); 32] = [
    ("black", 0x111111),
    ("charcoal", 0x3a3d42),
    ("grey", 0x808080),
    ("silver", 0xc0c0c0),
    ("white", 0xf5f5f5),
    ("brick red", 0xa23a2a),
    ("bright red", 0xe02020),
    ("burgundy", 0x6d1a2e),
    ("rose", 0xe0607e),
    ("pink", 0xf4a6c0),
    ("burnt orange", 0xc4561a),
    ("orange", 0xf08a1c),
    ("peach", 0xf5b890),
    ("brown", 0x6b4226),
    ("tan", 0xc8a77a),
    ("gold", 0xd4a017),
    ("yellow", 0xf2d822),
    ("olive", 0x7a7a2a),
    ("lime green", 0x8ac926),
    ("leaf green", 0x3a8a3a),
    ("forest green", 0x1f5a35),
    ("mint", 0x8fd9b6),
    ("deep teal", 0x136f6b),
    ("turquoise", 0x2ab5b0),
    ("sky blue", 0x5aaee6),
    ("bright blue", 0x2a62d8),
    ("navy", 0x1b2a5a),
    ("slate blue", 0x5a6a9a),
    ("lavender", 0xb4a0e0),
    ("purple", 0x7a3aa8),
    ("plum", 0x5a2a5a),
    ("magenta", 0xc0309a),
];

fn linear(hex: u32) -> Rgb {
    [16, 8, 0].map(|shift| linear_from_srgb(f64::from((hex >> shift) & 0xff) / 255.0))
}

/// `#rrggbb` of `colour`, clipped into the sRGB gamut.
pub fn hex(colour: Oklch) -> String {
    let [r, g, b] = colour
        .to_linear()
        .map(|c| (srgb_from_linear(c.clamp(0.0, 1.0)) * 255.0).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// The name nearest `colour`.
pub fn name(colour: Oklch) -> &'static str {
    nearest(colour.to_linear().map(|c| c.clamp(0.0, 1.0)))
}

fn nearest(at: Rgb) -> &'static str {
    NAMES
        .iter()
        .min_by(|a, b| distance(at, linear(a.1)).total_cmp(&distance(at, linear(b.1))))
        .map_or("grey", |(name, _)| name)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // test fixtures are literals
mod tests {
    use super::*;

    #[test]
    fn a_colour_is_named_by_its_nearest_name_and_written_as_hex() {
        for (written, expected) in [
            ("oklch(0.55 0.1 195)", "deep teal"),
            ("oklch(0.45 0.13 260)", "slate blue"),
            ("oklch(0.5 0.15 35)", "brick red"),
        ] {
            let colour = Oklch::parse(written).unwrap();
            assert_eq!(name(colour), expected, "{written}");
        }
        assert_eq!(hex(Oklch::parse("oklch(1 0 0)").unwrap()), "#ffffff");
        assert_eq!(hex(Oklch::parse("oklch(0 0 0)").unwrap()), "#000000");
    }

    #[test]
    fn every_name_is_its_own_nearest() {
        for (expected, value) in NAMES {
            assert_eq!(nearest(linear(value)), expected);
        }
    }
}
