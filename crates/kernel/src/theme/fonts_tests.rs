//! The bundled fonts against the kernel's font table (part (e) of
//! docs/design/themes.md): each web face's files are on disk and weigh what
//! the table says, cover Latin Extended A but for their recorded gaps, and
//! `static/fonts/metrics.toml` holds the fallback overrides recomputed from
//! them.

use std::fmt::Write as _;
use std::path::PathBuf;

use super::settings::FontId;

/// A system face a web face falls back to while it loads.
struct Fallback {
    name: &'static str,
    units_per_em: f64,
    avg_char_width: f64,
}

// `head.unitsPerEm` and `OS/2.xAvgCharWidth` of the Monotype faces Windows
// and macOS both ship, as published in each font's own tables (Arial 5.01.2x,
// Georgia 5.00x-4, Courier New 5.00.2x, read from
// /System/Library/Fonts/Supplemental on macOS 27). Their `xAvgCharWidth` is
// the weighted average `avg_char_width` computes (904.46, 901.99 and 1229).
// The overrides need no other fallback metric: ascent, descent and line gap
// are the web face's.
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

fn fallback(font: FontId) -> Fallback {
    match font {
        FontId::AtkinsonHyperlegibleNext | FontId::PublicSans => ARIAL,
        FontId::Literata | FontId::SourceSerif4 | FontId::Fraunces | FontId::Newsreader => GEORGIA,
        FontId::JetbrainsMono => COURIER_NEW,
        FontId::SystemSans | FontId::SystemSerif => unreachable!("a system stack loads no file"),
    }
}

/// The code points of Latin Extended A (U+0100 to U+017F) each upstream
/// face lacks, as shipped; docs/design/themes.md names the languages they
/// touch.
const GAPS: &[(FontId, &str, &str)] = &[
    (
        FontId::AtkinsonHyperlegibleNext,
        "roman",
        "ĈĉĔĕĜĝĤĥĨĩĬĭĴĵĸĿŀŉŊŋŌōŎŏŖŗŜŝŦŧŨũŬŭſ",
    ),
    (
        FontId::AtkinsonHyperlegibleNext,
        "italic",
        "ĈĉĔĕĜĝĤĥĨĩĬĭĴĵĸĿŀŉŊŋŌōŎŏŖŗŜŝŦŧŨũŬŭſ",
    ),
    (FontId::Literata, "roman", "ſ"),
    (FontId::Literata, "italic", "ſ"),
    (FontId::SourceSerif4, "roman", "ĬĭĲĳŦŧ"),
    (FontId::SourceSerif4, "italic", "ĬĭĲĳŦŧ"),
    (FontId::Fraunces, "roman", "ŉſ"),
    (FontId::Fraunces, "italic", "đŉſ"),
    (FontId::Newsreader, "roman", "Ĳĳŉſ"),
    (FontId::Newsreader, "italic", "Ĳĳŉſ"),
    (FontId::PublicSans, "roman", "Ĳĳŉſ"),
    (FontId::PublicSans, "italic", "Ĳĳŉſ"),
    (FontId::JetbrainsMono, "roman", "Ĳĳ"),
];

fn fonts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../static/fonts")
}

fn path(font: FontId, style: &str) -> PathBuf {
    fonts_dir()
        .join(font.as_str())
        .join(format!("{style}.woff2"))
}

/// Every web face's roman and italic file found on disk.
fn files() -> Vec<(FontId, &'static str, PathBuf)> {
    FontId::ALL
        .iter()
        .filter(|f| f.face().web)
        .flat_map(|&font| ["roman", "italic"].map(|style| (font, style, path(font, style))))
        .filter(|(_, _, path)| path.is_file())
        .collect()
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
    for (font, style, path) in files() {
        let sfnt = open(&path);
        let face = parse(&sfnt);
        let fallback = fallback(font);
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

/// The average advance of Latin text in font units: `xAvgCharWidth` as
/// version 1 of the OS/2 table defined it, the lowercase letters and the
/// space weighted by their frequency in English. The field's later meaning,
/// the mean of every glyph, measures a font's coverage rather than its text.
fn avg_char_width(face: &ttf_parser::Face<'_>) -> f64 {
    const WEIGHTS: [(char, u16); 27] = [
        ('a', 64),
        ('b', 14),
        ('c', 27),
        ('d', 35),
        ('e', 100),
        ('f', 20),
        ('g', 14),
        ('h', 42),
        ('i', 63),
        ('j', 3),
        ('k', 6),
        ('l', 35),
        ('m', 20),
        ('n', 56),
        ('o', 56),
        ('p', 17),
        ('q', 4),
        ('r', 49),
        ('s', 56),
        ('t', 71),
        ('u', 31),
        ('v', 10),
        ('w', 18),
        ('x', 3),
        ('y', 18),
        ('z', 2),
        (' ', 166),
    ];
    let advance = |c: char| {
        face.glyph_index(c)
            .and_then(|g| face.glyph_hor_advance(g))
            .map_or(0.0, f64::from)
    };
    WEIGHTS
        .iter()
        .map(|&(c, w)| advance(c) * f64::from(w))
        .sum::<f64>()
        / 1000.0
}

#[test]
fn the_font_table_weighs_the_bundled_files() {
    for &font in FontId::ALL.iter().filter(|f| f.face().web) {
        let face = font.face();
        assert!(
            path(font, "roman").is_file(),
            "{} has no roman",
            font.as_str()
        );
        for (style, kb) in [("roman", face.roman_kb), ("italic", face.italic_kb)] {
            let bytes = std::fs::metadata(path(font, style)).map_or(0, |m| m.len());
            assert_eq!(
                u64::from(kb),
                bytes.div_ceil(1000),
                "{} {style}: the table's KB against {bytes} bytes on disk",
                font.as_str()
            );
        }
    }
}

#[test]
fn every_bundled_face_lacks_only_its_recorded_latin_extended_a_gaps() {
    let files = files();
    assert_eq!(files.len(), GAPS.len(), "one recorded gap list per file");
    for (font, style, path) in files {
        let sfnt = open(&path);
        let face = parse(&sfnt);
        let missing: String = ('\u{100}'..='\u{17f}')
            .filter(|&c| face.glyph_index(c).is_none())
            .collect();
        let recorded = GAPS
            .iter()
            .find(|(f, s, _)| *f == font && *s == style)
            .map(|(_, _, gaps)| *gaps);
        assert_eq!(
            Some(missing.as_str()),
            recorded,
            "{} {style}",
            font.as_str()
        );
    }
}

/// The file at `path` is `want`, or is made so with `UPDATE_FONT_METRICS=1`.
fn assert_generated(path: &std::path::Path, want: &str) {
    if std::env::var("UPDATE_FONT_METRICS").is_ok_and(|v| v == "1") {
        std::fs::write(path, want).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
    assert_eq!(
        std::fs::read_to_string(path).unwrap_or_default(),
        want,
        "{} is stale: rerun with UPDATE_FONT_METRICS=1",
        path.display()
    );
}

#[test]
fn metrics_toml_matches_the_font_files() {
    assert_generated(&fonts_dir().join("metrics.toml"), &metrics_toml());
}

/// The customise screen names each heading and body font in its own face.
#[test]
fn the_font_specimens_use_the_faces_the_pages_load() {
    let mut css = String::from(
        "/* Each heading and body font's name in its own face, on the customise screen.\n   \
         Written by `UPDATE_FONT_METRICS=1 cargo test -p trovato-kernel --lib fonts_tests`. */\n",
    );
    for font in FontId::ALL.iter().filter(|f| !f.face().monospace) {
        if let Some(family) = super::webfont::family(*font) {
            css.extend(family.roman.rules);
        }
        css.push_str(&format!(
            ".font-specimen--{} {{\n    font-family: {};\n}}\n",
            font.as_str(),
            font.stack()
        ));
    }
    let path = fonts_dir().join("../css/admin-font-specimens.css");
    assert_generated(&path, &css);
}
