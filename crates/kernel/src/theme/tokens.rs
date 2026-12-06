//! The design tokens a theme declares for display settings
//! (`docs/design/display.md`, "1. Settings schema, one mechanism"): its
//! breakpoints, its gap scale and its colour token names.
//!
//! A setting of kind `spacing`, `color` or `responsive` is checked against
//! these, so a value is always a name the theme knows and never raw CSS.
//! Every key is optional in `theme.toml`: a theme that declares none gets
//! [`ThemeTokens::default`], the stock theme's, and a theme with a `base`
//! inherits each declaration its base made unless it makes its own.
//!
//! ```toml
//! color_tokens = ["highlight", "brand"]   # beside text, surface, accent, muted
//!
//! [breakpoints]          # widths in CSS pixels; `base` is always there
//! sm = 640
//! md = 768
//! lg = 1024
//! xl = 1280
//!
//! [gap_scale]            # rem per gap token; `none` is always 0
//! xs = 0.25
//! sm = 0.5
//! ```
//!
//! `color_tokens` is a top level key, so it comes before the first table.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A breakpoint a `responsive` value may name, smallest first. `base` is
/// every width; the others start at the width the theme declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Breakpoint {
    /// Every width: the value when no larger breakpoint applies.
    Base,
    /// Small screens and up.
    Sm,
    /// Medium screens and up.
    Md,
    /// Large screens and up.
    Lg,
    /// Extra large screens and up.
    Xl,
}

impl Breakpoint {
    /// Every breakpoint, smallest first.
    pub const ALL: [Breakpoint; 5] = [Self::Base, Self::Sm, Self::Md, Self::Lg, Self::Xl];

    /// The key a value and a manifest use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Sm => "sm",
            Self::Md => "md",
            Self::Lg => "lg",
            Self::Xl => "xl",
        }
    }

    /// The breakpoint named `key`.
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.as_str() == key)
    }
}

/// The gap scale's token names, smallest first: the only values a `spacing`
/// setting may hold. Every theme has all of them; a theme declares how
/// wide each is.
pub const GAP_TOKENS: [&str; 6] = ["none", "xs", "sm", "md", "lg", "xl"];

/// The stock gap widths in rem, in [`GAP_TOKENS`] order. `static/css/base.css`
/// sets `--gap-<token>` to these times `--space-scale`, so a theme's density
/// scales them.
pub const STOCK_GAPS_REM: [f64; 6] = [0.0, 0.25, 0.5, 1.0, 1.5, 2.5];

/// The colour tokens every theme has; a theme's `color_tokens` add to them.
pub const STOCK_COLOR_TOKENS: [&str; 4] = ["text", "surface", "accent", "muted"];

/// The fixed aspect ratios an `aspect_ratio` setting may hold.
pub const ASPECT_RATIOS: [&str; 8] = ["auto", "1:1", "4:3", "3:2", "16:9", "21:9", "2:3", "3:4"];

/// The stock breakpoint widths in CSS pixels, `sm` to `xl`.
pub const STOCK_BREAKPOINTS: [(Breakpoint, u32); 4] = [
    (Breakpoint::Sm, 640),
    (Breakpoint::Md, 768),
    (Breakpoint::Lg, 1024),
    (Breakpoint::Xl, 1280),
];

/// The widest breakpoint a theme may declare, in CSS pixels.
pub const MAX_BREAKPOINT_PX: u32 = 4096;

/// The widest gap a theme may declare, in rem.
pub const MAX_GAP_REM: f64 = 16.0;

/// The most colour tokens a theme may add.
pub const MAX_COLOR_TOKENS: usize = 32;

/// A theme's display tokens, after inheritance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThemeTokens {
    /// The breakpoints it declares beyond `base`, with their widths,
    /// smallest first.
    pub breakpoints: Vec<(Breakpoint, u32)>,
    /// Each gap token's width in rem, in [`GAP_TOKENS`] order.
    pub gaps: Vec<(String, f64)>,
    /// Its colour token names: the stock ones, then its own.
    pub colors: Vec<String>,
}

impl Default for ThemeTokens {
    /// The stock theme's: all four breakpoints, the stock gaps and colour
    /// tokens.
    fn default() -> Self {
        Self {
            breakpoints: STOCK_BREAKPOINTS.to_vec(),
            gaps: GAP_TOKENS
                .iter()
                .zip(STOCK_GAPS_REM)
                .map(|(name, rem)| ((*name).to_string(), rem))
                .collect(),
            colors: STOCK_COLOR_TOKENS
                .iter()
                .map(|c| (*c).to_string())
                .collect(),
        }
    }
}

impl ThemeTokens {
    /// Whether `breakpoint` is one the theme declares (`base` always is).
    pub fn declares(&self, breakpoint: Breakpoint) -> bool {
        breakpoint == Breakpoint::Base || self.breakpoints.iter().any(|(b, _)| *b == breakpoint)
    }

    /// `base` and the declared breakpoints, smallest first.
    pub fn declared(&self) -> Vec<Breakpoint> {
        std::iter::once(Breakpoint::Base)
            .chain(self.breakpoints.iter().map(|(b, _)| *b))
            .collect()
    }

    /// Whether `name` is a gap token.
    pub fn has_gap(&self, name: &str) -> bool {
        self.gaps.iter().any(|(g, _)| g == name)
    }

    /// Whether `name` is one of the theme's colour tokens.
    pub fn has_color(&self, name: &str) -> bool {
        self.colors.iter().any(|c| c == name)
    }
}

/// What `theme.toml` declares about display tokens, before inheritance.
/// Each key is optional; an unknown key in a table is refused, since a theme
/// cannot invent a breakpoint or a gap token.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ManifestTokens {
    /// `[breakpoints]`: widths for `sm`, `md`, `lg`, `xl`, any subset.
    #[serde(default)]
    pub breakpoints: Option<ManifestBreakpoints>,
    /// `[gap_scale]`: rem per gap token, any subset; the rest keep their
    /// inherited width.
    #[serde(default)]
    pub gap_scale: Option<ManifestGaps>,
    /// `color_tokens`: colour token names beside the stock ones.
    #[serde(default)]
    pub color_tokens: Option<Vec<String>>,
}

/// `[breakpoints]` in `theme.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestBreakpoints {
    /// Small screens, in CSS pixels.
    pub sm: Option<u32>,
    /// Medium screens.
    pub md: Option<u32>,
    /// Large screens.
    pub lg: Option<u32>,
    /// Extra large screens.
    pub xl: Option<u32>,
}

/// `[gap_scale]` in `theme.toml`; `none` is always 0 and cannot be set.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestGaps {
    /// Extra small, in rem.
    pub xs: Option<f64>,
    /// Small.
    pub sm: Option<f64>,
    /// Medium.
    pub md: Option<f64>,
    /// Large.
    pub lg: Option<f64>,
    /// Extra large.
    pub xl: Option<f64>,
}

impl ManifestTokens {
    /// These declarations over `base`'s tokens: a declared table replaces
    /// the inherited breakpoints, sets the named gaps, and adds colour
    /// tokens. Breakpoint widths must grow with the breakpoint, gaps must
    /// not shrink up the scale, and a colour token must be a new name.
    pub fn apply(&self, base: &ThemeTokens) -> Result<ThemeTokens, String> {
        let mut tokens = base.clone();
        if let Some(b) = &self.breakpoints {
            let declared: Vec<(Breakpoint, u32)> = [
                (Breakpoint::Sm, b.sm),
                (Breakpoint::Md, b.md),
                (Breakpoint::Lg, b.lg),
                (Breakpoint::Xl, b.xl),
            ]
            .into_iter()
            .filter_map(|(bp, w)| w.map(|w| (bp, w)))
            .collect();
            let mut last = 0;
            for (bp, width) in &declared {
                if *width == 0 || *width > MAX_BREAKPOINT_PX {
                    return Err(format!(
                        "[breakpoints] {} = {width} must be 1 to {MAX_BREAKPOINT_PX}",
                        bp.as_str()
                    ));
                }
                if *width <= last {
                    return Err(format!(
                        "[breakpoints] {} = {width} must be wider than the breakpoint before it",
                        bp.as_str()
                    ));
                }
                last = *width;
            }
            tokens.breakpoints = declared;
        }
        if let Some(g) = &self.gap_scale {
            for (name, rem) in [
                ("xs", g.xs),
                ("sm", g.sm),
                ("md", g.md),
                ("lg", g.lg),
                ("xl", g.xl),
            ] {
                let Some(rem) = rem else { continue };
                if !rem.is_finite() || !(0.0..=MAX_GAP_REM).contains(&rem) {
                    return Err(format!(
                        "[gap_scale] {name} = {rem} must be 0 to {MAX_GAP_REM} rem"
                    ));
                }
                if let Some(slot) = tokens.gaps.iter_mut().find(|(n, _)| n == name) {
                    slot.1 = rem;
                }
            }
            if tokens.gaps.windows(2).any(|w| w[1].1 < w[0].1) {
                return Err(
                    "[gap_scale] each gap must be at least as wide as the one before".into(),
                );
            }
        }
        if let Some(colors) = &self.color_tokens {
            if colors.len() > MAX_COLOR_TOKENS {
                return Err(format!(
                    "color_tokens lists {}; at most {MAX_COLOR_TOKENS}",
                    colors.len()
                ));
            }
            for color in colors {
                if !super::settings::is_palette_id(color) {
                    return Err(format!("color token {color:?} is not a token name"));
                }
                if tokens.has_color(color) {
                    return Err(format!("color token {color} is already declared"));
                }
                tokens.colors.push(color.clone());
            }
        }
        Ok(tokens)
    }
}

/// The gap widths as `--gap-<token>` lengths, for a caller that writes them
/// (`static/css/base.css` holds the stock ones).
pub fn gap_custom_properties(tokens: &ThemeTokens) -> BTreeMap<String, String> {
    tokens
        .gaps
        .iter()
        .map(|(name, rem)| {
            (
                format!("--gap-{name}"),
                format!("calc({rem}rem * var(--space-scale, 1))"),
            )
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn manifest(text: &str) -> ManifestTokens {
        toml::from_str(text).unwrap()
    }

    /// The example in this module's documentation parses as written.
    #[test]
    fn the_documented_example_parses() {
        let source = include_str!("tokens.rs");
        let example: String = source
            .lines()
            .skip_while(|l| *l != "//! ```toml")
            .skip(1)
            .take_while(|l| *l != "//! ```")
            .map(|l| format!("{}\n", l.trim_start_matches("//!").trim_start()))
            .collect();
        let tokens = toml::from_str::<ManifestTokens>(&example)
            .unwrap()
            .apply(&ThemeTokens::default())
            .unwrap();
        assert!(tokens.has_color("brand") && tokens.has_color("highlight"));
        assert_eq!(tokens.gaps[1], ("xs".to_string(), 0.25));
    }

    #[test]
    fn a_theme_that_declares_nothing_has_the_stock_tokens() {
        let tokens = ManifestTokens::default()
            .apply(&ThemeTokens::default())
            .unwrap();
        assert_eq!(tokens, ThemeTokens::default());
        assert_eq!(
            tokens.declared(),
            vec![
                Breakpoint::Base,
                Breakpoint::Sm,
                Breakpoint::Md,
                Breakpoint::Lg,
                Breakpoint::Xl
            ]
        );
    }

    #[test]
    fn declarations_replace_breakpoints_set_gaps_and_add_colours() {
        let tokens = manifest(
            "color_tokens = [\"brand\"]\n[breakpoints]\nsm = 600\nlg = 1100\n[gap_scale]\nxl = 4\n",
        )
        .apply(&ThemeTokens::default())
        .unwrap();
        assert_eq!(
            tokens.breakpoints,
            vec![(Breakpoint::Sm, 600), (Breakpoint::Lg, 1100)]
        );
        assert!(!tokens.declares(Breakpoint::Md));
        assert!(tokens.has_gap("xl"));
        assert_eq!(tokens.gaps.last().unwrap().1, 4.0);
        assert!(tokens.has_color("brand") && tokens.has_color("text"));
    }

    #[test]
    fn bad_declarations_are_refused() {
        for (text, needle) in [
            ("[breakpoints]\nsm = 900\nmd = 800\n", "wider"),
            ("[breakpoints]\nxxl = 9\n", "xxl"),
            ("[gap_scale]\nnone = 1\n", "none"),
            ("[gap_scale]\nxs = 9\n", "at least as wide"),
            ("color_tokens = [\"text\"]\n", "already"),
            ("color_tokens = [\"Bad Name\"]\n", "not a token"),
        ] {
            let err = toml::from_str::<ManifestTokens>(text)
                .map_err(|e| e.to_string())
                .and_then(|m| m.apply(&ThemeTokens::default()))
                .unwrap_err();
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn stock_gaps_are_the_base_stylesheet_ones() {
        let css = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/css/base.css"),
        )
        .unwrap();
        for (name, value) in gap_custom_properties(&ThemeTokens::default()) {
            assert!(
                css.contains(&format!("{name}: {value};")),
                "base.css lacks {name}: {value}"
            );
        }
    }
}
