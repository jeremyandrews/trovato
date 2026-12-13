//! The bundled web fonts as the compiler writes them (themes part (e),
//! `docs/design/themes.md`, "Part (e), second half"): per face its
//! `@font-face` rule, its metric matched fallback rule and its versioned
//! URL, all `&'static str`, so a sheet stays a function of typed values.
//!
//! The hashes, sizes and overrides below are held to `static/fonts/` and
//! `static/fonts/metrics.toml` by the tests at the end of this file.

use super::settings::FontId;

macro_rules! sans {
    () => {
        "-apple-system, BlinkMacSystemFont, \"Segoe UI\", Roboto, \"Helvetica Neue\", Arial, sans-serif"
    };
}
macro_rules! serif {
    () => {
        "ui-serif, \"Iowan Old Style\", \"Palatino Linotype\", Palatino, Georgia, serif"
    };
}
macro_rules! mono {
    () => {
        "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"
    };
}

/// The system sans serif stack, the same as `static/css/base.css`'s `body`.
pub const SYSTEM_SANS: &str = sans!();
/// The system serif stack.
pub const SYSTEM_SERIF: &str = serif!();
/// The system monospace stack.
pub const SYSTEM_MONO: &str = mono!();

/// One file of a family and the rules that load it.
#[derive(Debug)]
pub struct Face {
    /// The file's name in `static/fonts/<id>/`, without `.woff2`.
    pub file: &'static str,
    /// The file's `font-weight` descriptor.
    pub weight: &'static str,
    /// The fallback rule's `font-weight` descriptor.
    pub fallback_weight: &'static str,
    /// The first 16 hex characters of the file's SHA-256.
    pub hash: &'static str,
    /// The system face the fallback rule names in `local()`.
    pub local: &'static str,
    /// The fallback's `size-adjust`, `ascent-override` and
    /// `descent-override`, as `static/fonts/metrics.toml` has them.
    pub size_adjust: &'static str,
    /// The fallback's `ascent-override`.
    pub ascent: &'static str,
    /// The fallback's `descent-override`.
    pub descent: &'static str,
    /// The file's URL, versioned by its content.
    pub url: &'static str,
    /// The face's `@font-face` rule, then its fallback's.
    pub rules: [&'static str; 2],
}

/// A bundled family: its stack and its roman and italic files.
#[derive(Debug)]
pub struct Family {
    /// The font this family is.
    pub id: FontId,
    /// The family name the `@font-face` rules declare.
    pub name: &'static str,
    /// The web face, its fallback face, then the system stack.
    pub stack: &'static str,
    /// The roman file.
    pub roman: Face,
    /// The italic file, for a family that has one.
    pub italic: Option<Face>,
}

macro_rules! face {
    ($dir:literal, $name:literal, $style:literal, $file:literal, $weight:literal, $fallback_weight:literal, $hash:literal, $local:literal, $size:literal, $ascent:literal, $descent:literal) => {
        Face {
            file: $file,
            weight: $weight,
            fallback_weight: $fallback_weight,
            hash: $hash,
            local: $local,
            size_adjust: $size,
            ascent: $ascent,
            descent: $descent,
            url: concat!("/static/fonts/", $dir, "/", $file, ".woff2?v=", $hash),
            rules: [
                concat!(
                    "@font-face {\n    font-family: \"",
                    $name,
                    "\";\n    font-style: ",
                    $style,
                    ";\n    font-weight: ",
                    $weight,
                    ";\n    font-display: optional;\n    src: url(/static/fonts/",
                    $dir,
                    "/",
                    $file,
                    ".woff2?v=",
                    $hash,
                    ") format(\"woff2\");\n}\n"
                ),
                concat!(
                    "@font-face {\n    font-family: \"",
                    $name,
                    " Fallback\";\n    font-style: ",
                    $style,
                    ";\n    font-weight: ",
                    $fallback_weight,
                    ";\n    src: local(\"",
                    $local,
                    "\");\n    size-adjust: ",
                    $size,
                    ";\n    ascent-override: ",
                    $ascent,
                    ";\n    descent-override: ",
                    $descent,
                    ";\n    line-gap-override: 0%;\n}\n"
                ),
            ],
        }
    };
}

/// Every bundled family, in the order of `static/fonts/metrics.toml`.
pub static FAMILIES: [Family; 7] = [
    Family {
        id: FontId::AtkinsonHyperlegibleNext,
        name: "Atkinson Hyperlegible Next",
        stack: concat!(
            "\"Atkinson Hyperlegible Next\", \"Atkinson Hyperlegible Next Fallback\", ",
            sans!()
        ),
        roman: face!(
            "atkinson-hyperlegible-next",
            "Atkinson Hyperlegible Next",
            "normal",
            "roman",
            "200 800",
            "400",
            "abde1ad5cf78b9ac",
            "Arial",
            "100.04%",
            "98.36%",
            "31.59%"
        ),
        italic: Some(face!(
            "atkinson-hyperlegible-next",
            "Atkinson Hyperlegible Next",
            "italic",
            "italic",
            "200 800",
            "400",
            "34491c5a87f711d3",
            "Arial Italic",
            "100.08%",
            "98.32%",
            "31.57%"
        )),
    },
    Family {
        id: FontId::Literata,
        name: "Literata",
        stack: concat!("\"Literata\", \"Literata Fallback\", ", serif!()),
        roman: face!(
            "literata",
            "Literata",
            "normal",
            "roman",
            "400",
            "400",
            "94f47c83bbae42da",
            "Georgia",
            "108.44%",
            "108.54%",
            "28.40%"
        ),
        italic: Some(face!(
            "literata",
            "Literata",
            "italic",
            "italic",
            "400",
            "400",
            "b634bb32aa92e7dd",
            "Georgia Italic",
            "102.63%",
            "114.68%",
            "30.01%"
        )),
    },
    Family {
        id: FontId::SourceSerif4,
        name: "Source Serif 4",
        stack: concat!(
            "\"Source Serif 4\", \"Source Serif 4 Fallback\", ",
            serif!()
        ),
        roman: face!(
            "source-serif-4",
            "Source Serif 4",
            "normal",
            "roman",
            "400",
            "400",
            "6b053e98f0838afe",
            "Georgia",
            "101.78%",
            "101.79%",
            "32.91%"
        ),
        italic: Some(face!(
            "source-serif-4",
            "Source Serif 4",
            "italic",
            "italic",
            "400",
            "400",
            "ca3b17ed1e3e668f",
            "Georgia Italic",
            "93.87%",
            "110.37%",
            "35.69%"
        )),
    },
    Family {
        id: FontId::Fraunces,
        name: "Fraunces",
        stack: concat!("\"Fraunces\", \"Fraunces Fallback\", ", serif!()),
        roman: face!(
            "fraunces",
            "Fraunces",
            "normal",
            "roman",
            "600",
            "600",
            "7c535808bb92b240",
            "Georgia Bold",
            "110.14%",
            "88.80%",
            "23.15%"
        ),
        italic: Some(face!(
            "fraunces",
            "Fraunces",
            "italic",
            "italic",
            "600",
            "600",
            "92f891087dab0d4c",
            "Georgia Bold Italic",
            "106.11%",
            "92.17%",
            "24.03%"
        )),
    },
    Family {
        id: FontId::Newsreader,
        name: "Newsreader",
        stack: concat!("\"Newsreader\", \"Newsreader Fallback\", ", serif!()),
        roman: face!(
            "newsreader",
            "Newsreader",
            "normal",
            "roman",
            "700",
            "700",
            "4785c0388ea38c0b",
            "Georgia Bold",
            "110.54%",
            "69.43%",
            "21.03%"
        ),
        italic: Some(face!(
            "newsreader",
            "Newsreader",
            "italic",
            "italic",
            "700",
            "700",
            "9a29791366e5afbb",
            "Georgia Bold Italic",
            "105.86%",
            "72.50%",
            "21.96%"
        )),
    },
    Family {
        id: FontId::PublicSans,
        name: "Public Sans",
        stack: concat!("\"Public Sans\", \"Public Sans Fallback\", ", sans!()),
        roman: face!(
            "public-sans",
            "Public Sans",
            "normal",
            "roman",
            "400",
            "400",
            "f3931c3c3ec53010",
            "Arial",
            "105.51%",
            "90.03%",
            "21.32%"
        ),
        italic: Some(face!(
            "public-sans",
            "Public Sans",
            "italic",
            "italic",
            "400",
            "400",
            "e5cb026df0e1d5ce",
            "Arial Italic",
            "102.15%",
            "93.00%",
            "22.03%"
        )),
    },
    Family {
        id: FontId::JetbrainsMono,
        name: "JetBrains Mono",
        stack: concat!("\"JetBrains Mono\", \"JetBrains Mono Fallback\", ", mono!()),
        roman: face!(
            "jetbrains-mono",
            "JetBrains Mono",
            "normal",
            "roman",
            "400",
            "400",
            "a9cb1cd82332b23a",
            "Courier New",
            "99.98%",
            "102.02%",
            "30.00%"
        ),
        italic: None,
    },
];

impl Family {
    /// The family's italic file, or its roman when `italic` is false.
    pub fn face(&self, italic: bool) -> Option<&Face> {
        if italic {
            self.italic.as_ref()
        } else {
            Some(&self.roman)
        }
    }
}

/// The bundled family of `id`; `None` for a system stack.
pub fn family(id: FontId) -> Option<&'static Family> {
    FAMILIES.iter().find(|family| family.id == id)
}

/// The URL of the blog's body face to preload: its roman file, if the body
/// face is a web font.
pub fn preload_url(body: FontId) -> Option<&'static str> {
    family(body).map(|family| family.roman.url)
}

/// The rules a sheet starts with: a web face and its fallback for each file
/// the page can use (the heading's roman, the body's roman and italic, the
/// code face's roman), each file once.
pub fn rules(heading: FontId, body: FontId, code: Option<FontId>) -> Vec<&'static str> {
    let mut wanted = vec![(heading, false), (body, false), (body, true)];
    wanted.extend(code.map(|code| (code, false)));
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for (font, italic) in wanted {
        if seen.contains(&(font, italic)) {
            continue;
        }
        seen.push((font, italic));
        if let Some(face) = family(font).and_then(|family| family.face(italic)) {
            out.extend(face.rules);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn fonts_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/fonts")
    }

    fn faces() -> Vec<(&'static Family, &'static Face)> {
        FAMILIES
            .iter()
            .flat_map(|family| {
                std::iter::once(&family.roman)
                    .chain(&family.italic)
                    .map(move |face| (family, face))
            })
            .collect()
    }

    #[test]
    fn every_web_font_has_a_family_and_no_system_stack_has() {
        for font in FontId::ALL {
            assert_eq!(family(*font).is_some(), font.face().web, "{font:?}");
        }
        let italic_files = FAMILIES.iter().filter(|f| f.italic.is_some()).count();
        assert_eq!(italic_files, 6, "JetBrains Mono alone has no italic");
    }

    #[test]
    fn each_url_carries_the_hash_of_its_file() {
        for (family, face) in faces() {
            let path = fonts_dir()
                .join(family.id.as_str())
                .join(format!("{}.woff2", face.file));
            let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert_eq!(
                face.hash,
                &hex::encode(Sha256::digest(&bytes))[..16],
                "{}",
                path.display()
            );
            assert_eq!(
                face.url,
                format!(
                    "/static/fonts/{}/{}.woff2?v={}",
                    family.id.as_str(),
                    face.file,
                    face.hash
                )
            );
        }
    }

    #[test]
    fn each_fallback_matches_metrics_toml() {
        let toml: toml::Table = std::fs::read_to_string(fonts_dir().join("metrics.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let percent = |entry: &toml::Table, key: &str| {
            let ratio = entry[key].as_float().unwrap();
            if ratio == 0.0 {
                "0%".to_string()
            } else {
                format!("{:.2}%", ratio * 100.0)
            }
        };
        for (family, face) in faces() {
            let entry = toml[family.id.as_str()][face.file].as_table().unwrap();
            let system = entry["fallback"].as_str().unwrap();
            let bold = if face.weight.parse::<u16>().is_ok_and(|w| w >= 600) {
                " Bold"
            } else {
                ""
            };
            let italic = if face.file == "italic" { " Italic" } else { "" };
            assert_eq!(
                face.local,
                format!("{system}{bold}{italic}"),
                "{}",
                face.url
            );
            assert_eq!(
                face.size_adjust,
                percent(entry, "size_adjust"),
                "{}",
                face.url
            );
            assert_eq!(
                face.ascent,
                percent(entry, "ascent_override"),
                "{}",
                face.url
            );
            assert_eq!(
                face.descent,
                percent(entry, "descent_override"),
                "{}",
                face.url
            );
            assert_eq!(percent(entry, "line_gap_override"), "0%", "{}", face.url);
        }
    }

    #[test]
    fn a_web_face_is_font_display_optional_and_a_fallback_loads_no_file() {
        for (_, face) in faces() {
            let [web, fallback] = face.rules;
            assert!(web.contains("font-display: optional;"), "{web}");
            assert!(web.contains(&format!("url({})", face.url)), "{web}");
            assert!(!fallback.contains("url("), "{fallback}");
            assert!(fallback.contains(&format!("local(\"{}\")", face.local)));
        }
    }

    #[test]
    fn the_rules_cover_the_files_a_page_can_use_once_each() {
        let count = |heading, body, code| rules(heading, body, code).len();
        assert_eq!(count(FontId::SystemSans, FontId::SystemSerif, None), 0);
        assert_eq!(count(FontId::Fraunces, FontId::Literata, None), 6);
        assert_eq!(count(FontId::Literata, FontId::Literata, None), 4);
        assert_eq!(
            count(
                FontId::Literata,
                FontId::SystemSans,
                Some(FontId::JetbrainsMono)
            ),
            4
        );
        assert_eq!(
            count(
                FontId::SystemSans,
                FontId::JetbrainsMono,
                Some(FontId::JetbrainsMono)
            ),
            2
        );
    }

    #[test]
    fn only_a_web_body_face_is_preloaded_and_only_its_roman() {
        assert_eq!(preload_url(FontId::SystemSerif), None);
        let url = preload_url(FontId::Literata).unwrap();
        assert!(
            url.starts_with("/static/fonts/literata/roman.woff2?v="),
            "{url}"
        );
    }
}
