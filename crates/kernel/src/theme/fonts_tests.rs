//! The bundled fonts against the kernel's font table (part (e) of
//! docs/design/themes.md): each web face's files are on disk and weigh what
//! the table says, cover Latin Extended A, and `static/fonts/metrics.toml`
//! holds the fallback overrides recomputed from them.

use std::fmt::Write as _;
use std::path::PathBuf;

use super::compile::{SYSTEM_MONO, SYSTEM_SANS, SYSTEM_SERIF};
use super::settings::FontId;

/// A system face a web face falls back to while it loads.
struct Fallback {
    name: &'static str,
    units_per_em: f64,
    avg_char_width: f64,
}

// `head.unitsPerEm` and `OS/2.xAvgCharWidth` of the Monotype faces Windows
// and macOS both ship, as published in each font's own tables (Arial 5.01.2x,
// Georgia 5.00x-4, Courier New 5.00.2x, read from /System/Library/Fonts/Supplemental
// on macOS 27; the same values Microsoft ships).
const ARIAL: Fallback = Fallback {
    name: "Arial",
    units_per_em: 2048.0,
    avg_char_width: 904.0,
};
const GEORGIA: Fallback = Fallback {
    name: "Georgia",
    units_per_em: 2048.0,
    avg_char_width: 901.0,
};
const COURIER_NEW: Fallback = Fallback {
    name: "Courier New",
    units_per_em: 2048.0,
    avg_char_width: 1229.0,
};

fn fonts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../static/fonts")
}

/// Every file the font table says a web face loads: its roman, and its
/// italic when it has one, with the size the table gives it.
fn files() -> Vec<(FontId, &'static str, u32, PathBuf)> {
    let mut files = Vec::new();
    for &font in FontId::ALL.iter().filter(|f| f.face().web) {
        let face = font.face();
        for (style, kb) in [("roman", face.roman_kb), ("italic", face.italic_kb)] {
            if style == "roman" || kb > 0 {
                let path = fonts_dir()
                    .join(font.as_str())
                    .join(format!("{style}.woff2"));
                files.push((font, style, kb, path));
            }
        }
    }
    files
}

/// The OpenType font a bundled WOFF2 file unpacks to.
fn open(path: &PathBuf) -> Vec<u8> {
    let woff2 = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    wuff::decompress_woff2(&woff2).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()))
}

fn parse(sfnt: &[u8]) -> ttf_parser::Face<'_> {
    ttf_parser::Face::parse(sfnt, 0).expect("an OpenType font")
}

/// `static/fonts/metrics.toml` as the font files give it: for each face its
/// fallback and the four overrides that make the fallback take the face's
/// space (`size-adjust` scales the fallback's average advance to the face's;
/// the other three are the face's own metrics over the adjusted em).
fn metrics_toml() -> String {
    let mut toml = String::from(
        "# The metric matched fallback of every bundled face, as ratios (1.0 is 100%).\n\
         # Written by `UPDATE_FONT_METRICS=1 cargo test -p trovato-kernel --lib fonts_tests`.\n",
    );
    for (font, style, _, path) in files() {
        let sfnt = open(&path);
        let face = parse(&sfnt);
        let fallback = match font.stack() {
            SYSTEM_SERIF => GEORGIA,
            SYSTEM_SANS => ARIAL,
            SYSTEM_MONO => COURIER_NEW,
            other => unreachable!("a web face falls back to a system stack, not {other}"),
        };
        let em = f64::from(face.units_per_em());
        let size_adjust =
            (avg_char_width(&face) / em) / (fallback.avg_char_width / fallback.units_per_em);
        let over = |metric: i16| f64::from(metric).abs() / em / size_adjust;
        writeln!(
            toml,
            "\n[{}.{style}]\nfallback = \"{}\"\nsize_adjust = {size_adjust:.4}\n\
             ascent_override = {:.4}\ndescent_override = {:.4}\nline_gap_override = {:.4}",
            font.as_str(),
            fallback.name,
            over(face.ascender()),
            over(face.descender()),
            over(face.line_gap()),
        )
        .expect("writing to a String");
    }
    toml
}

/// `OS/2.xAvgCharWidth`, which `ttf-parser` does not expose: the second
/// field of the table, after its version.
fn avg_char_width(face: &ttf_parser::Face<'_>) -> f64 {
    let os2 = face
        .raw_face()
        .table(ttf_parser::Tag::from_bytes(b"OS/2"))
        .expect("an OS/2 table");
    f64::from(i16::from_be_bytes([os2[2], os2[3]]))
}

#[test]
fn the_font_table_weighs_the_bundled_files() {
    for (font, style, kb, path) in files() {
        let font = font.as_str();
        let bytes = std::fs::metadata(&path)
            .unwrap_or_else(|e| panic!("{font} {style}: {}: {e}", path.display()))
            .len();
        assert_eq!(
            u64::from(kb),
            bytes.div_ceil(1000),
            "{font} {style}: the table's KB against {bytes} bytes"
        );
    }
}

#[test]
fn every_bundled_face_covers_latin_extended_a() {
    for (font, style, _, path) in files() {
        let font = font.as_str();
        let sfnt = open(&path);
        let face = parse(&sfnt);
        let missing: Vec<char> = ('\u{100}'..='\u{17f}')
            .filter(|&c| face.glyph_index(c).is_none())
            .collect();
        assert!(missing.is_empty(), "{font} {style} lacks {missing:?}");
    }
}

#[test]
fn metrics_toml_matches_the_font_files() {
    let path = fonts_dir().join("metrics.toml");
    let want = metrics_toml();
    if std::env::var("UPDATE_FONT_METRICS").is_ok_and(|v| v == "1") {
        std::fs::write(&path, &want).expect("writing static/fonts/metrics.toml");
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap_or_default(),
        want,
        "static/fonts/metrics.toml is stale: rerun with UPDATE_FONT_METRICS=1"
    );
}
