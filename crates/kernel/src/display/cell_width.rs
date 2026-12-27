//! How wide one cell of a spread is, for the `sizes` of the images in it
//! (`docs/design/display.md`, sections 4 and 5).
//!
//! Three parts, multiplied:
//!
//! - the [`ContentRegion`] the spread is drawn in: the viewport, no wider
//!   than the theme's page, less the sidebars standing beside it;
//! - the [`CellWidth`], a closed grammar: a fraction of that region at every
//!   width, one over an integer setting (`1/columns`), or a fraction per
//!   breakpoint;
//! - the column of the lens layout the image is in
//!   (`display::lens::Layout::column`).
//!
//! [`CellSizes`] holds the three and writes the attribute. Gaps and padding
//! are left out, so a cell is never said to be narrower than it is: a
//! browser may fetch a little more than it needs, never a blurred image.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use crate::settings_schema::{FieldKind, SettingsSchema, resolve_responsive};
use crate::theme::tokens::{Breakpoint, ThemeTokens};

/// The largest denominator a fraction may have: the finest grid a page is
/// laid out on.
pub const MAX_DENOMINATOR: u32 = 12;

/// What a refused value is told.
const GRAMMAR: &str = "must be a fraction of the content region (1/3), 1/<an integer setting>, or a fraction per breakpoint ({ base = \"1/1\", md = \"1/2\" })";

/// A part of a width: `numerator / denominator`, more than none and at most
/// the whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fraction {
    numerator: u32,
    denominator: u32,
}

impl Fraction {
    /// The whole width.
    pub const FULL: Self = Self {
        numerator: 1,
        denominator: 1,
    };

    /// One of `n` equal columns (the whole width for 0).
    pub fn one_of(n: u32) -> Self {
        Self {
            numerator: 1,
            denominator: n.max(1),
        }
    }

    /// `numerator / denominator`, which the caller knows to be a fraction.
    pub(crate) const fn new(numerator: u32, denominator: u32) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    /// Read `1/3`: two whole numbers, no spaces, no leading zeros, at most
    /// the whole and at most [`MAX_DENOMINATOR`] parts.
    fn parse(text: &str) -> Option<Self> {
        let number = |s: &str| -> Option<u32> {
            (!s.starts_with('0') && s.len() <= 2 && s.chars().all(|c| c.is_ascii_digit()))
                .then(|| s.parse().ok())
                .flatten()
        };
        let (n, d) = text.split_once('/')?;
        let (numerator, denominator) = (number(n)?, number(d)?);
        (numerator <= denominator && denominator <= MAX_DENOMINATOR).then_some(Self {
            numerator,
            denominator,
        })
    }

    /// Whether it is the whole width.
    fn is_full(self) -> bool {
        self.numerator == self.denominator
    }

    /// This part of that part, in lowest terms, so equal widths are written
    /// and compared alike.
    fn of(self, other: Self) -> Self {
        fn gcd(a: u32, b: u32) -> u32 {
            if b == 0 { a } else { gcd(b, a % b) }
        }
        let numerator = self.numerator.saturating_mul(other.numerator);
        let denominator = self.denominator.saturating_mul(other.denominator);
        let by = gcd(numerator, denominator).max(1);
        Self {
            numerator: numerator / by,
            denominator: denominator / by,
        }
    }

    /// This part of `width`, as a number.
    fn times(self, width: f64) -> f64 {
        width * f64::from(self.numerator) / f64::from(self.denominator)
    }
}

impl std::fmt::Display for Fraction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.numerator, self.denominator)
    }
}

impl Serialize for Fraction {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// One cell's width as a part of the content region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(into = "Value")]
pub enum CellWidth {
    /// One fraction at every width.
    Every(Fraction),
    /// One over the value of an integer setting, plain or `responsive`.
    PerSetting(String),
    /// A fraction per breakpoint; `base` is always there, and a breakpoint
    /// left out is the next smaller one's.
    PerBreakpoint(BTreeMap<Breakpoint, Fraction>),
}

impl From<CellWidth> for Value {
    fn from(width: CellWidth) -> Self {
        match width {
            CellWidth::Every(f) => Value::String(f.to_string()),
            CellWidth::PerSetting(name) => Value::String(format!("1/{name}")),
            CellWidth::PerBreakpoint(map) => Value::Object(
                map.into_iter()
                    .map(|(bp, f)| (bp.as_str().to_string(), Value::String(f.to_string())))
                    .collect(),
            ),
        }
    }
}

impl CellWidth {
    /// The whole content region: what a value that cannot be read is.
    pub const FULL: Self = Self::Every(Fraction::FULL);

    /// Read a value of the grammar, `schema` being the spread's settings,
    /// which `1/<setting>` must name an integer of.
    ///
    /// # Errors
    ///
    /// Why the value is not one.
    pub fn parse(value: &Value, schema: &SettingsSchema) -> Result<Self, String> {
        match value {
            Value::String(text) => {
                if let Some(fraction) = Fraction::parse(text) {
                    return Ok(Self::Every(fraction));
                }
                match text.strip_prefix("1/") {
                    Some(name) if crate::settings_schema::kind::is_machine_name(name) => {
                        Self::per_setting(name, schema)
                    }
                    _ => Err(format!("cell_width '{text}' {GRAMMAR}")),
                }
            }
            Value::Object(entries) => {
                let mut map = BTreeMap::new();
                for (key, value) in entries {
                    let breakpoint = Breakpoint::parse(key).ok_or_else(|| {
                        format!("cell_width names '{key}', which is no breakpoint")
                    })?;
                    let fraction = value.as_str().and_then(Fraction::parse).ok_or_else(|| {
                        format!("cell_width at '{key}' must be a fraction such as 1/3")
                    })?;
                    map.insert(breakpoint, fraction);
                }
                if !map.contains_key(&Breakpoint::Base) {
                    return Err("cell_width per breakpoint needs 'base'".to_string());
                }
                Ok(Self::PerBreakpoint(map))
            }
            _ => Err(format!("cell_width {GRAMMAR}")),
        }
    }

    /// `1/<name>`, when `name` is an integer setting of `schema`.
    fn per_setting(name: &str, schema: &SettingsSchema) -> Result<Self, String> {
        let integer = schema.setting(name).is_some_and(|s| match &s.kind {
            FieldKind::Integer { .. } => true,
            FieldKind::Number { integer, .. } => *integer,
            FieldKind::Responsive { of } => matches!(
                of.as_ref(),
                FieldKind::Integer { .. } | FieldKind::Number { integer: true, .. }
            ),
            _ => false,
        });
        if integer {
            Ok(Self::PerSetting(name.to_string()))
        } else {
            Err(format!(
                "cell_width divides by '{name}', which is not an integer setting"
            ))
        }
    }

    /// Read a value a gather stores: the grammar, or the free text it
    /// replaced (`100vw`, `100vw / <setting>`), which keeps its meaning as
    /// the content region and one over that setting.
    ///
    /// # Errors
    ///
    /// Why it is neither.
    pub fn parse_stored(value: &Value, schema: &SettingsSchema) -> Result<Self, String> {
        let Some(text) = value.as_str() else {
            return Self::parse(value, schema);
        };
        let mut parts = text.split('/').map(str::trim);
        if parts.next() != Some("100vw") {
            return Self::parse(value, schema);
        }
        match (parts.next(), parts.next()) {
            (None, _) => Ok(Self::FULL),
            (Some(name), None) => Self::per_setting(name, schema),
            _ => Err(format!("cell_width '{text}' divides more than once")),
        }
    }

    /// The fraction from each viewport width up, in pixels, smallest first
    /// and from 0, under `settings` and the theme's breakpoints.
    pub fn resolve(
        &self,
        settings: &Map<String, Value>,
        tokens: &ThemeTokens,
    ) -> Vec<(u32, Fraction)> {
        let from = |bp: Breakpoint| -> u32 {
            tokens
                .breakpoints
                .iter()
                .find(|(b, _)| *b == bp)
                .map_or(0, |(_, px)| *px)
        };
        let columns = |v: &Value| {
            Fraction::one_of(v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(1))
        };
        let mut out: Vec<(u32, Fraction)> = match self {
            Self::Every(fraction) => vec![(0, *fraction)],
            Self::PerSetting(name) => match settings.get(name) {
                Some(value) if value.is_object() => resolve_responsive(value, tokens)
                    .into_iter()
                    .map(|(bp, v)| (from(bp), columns(&v)))
                    .collect(),
                Some(value) => vec![(0, columns(value))],
                None => vec![(0, Fraction::FULL)],
            },
            // Folded as every responsive value is: a breakpoint the theme
            // does not declare counts from the next smaller one it does.
            Self::PerBreakpoint(_) => resolve_responsive(&Value::from(self.clone()), tokens)
                .into_iter()
                .filter_map(|(bp, v)| Some((from(bp), v.as_str().and_then(Fraction::parse)?)))
                .collect(),
        };
        if out.first().is_none_or(|(px, _)| *px > 0) {
            out.insert(0, (0, Fraction::FULL));
        }
        out
    }
}

/// How wide a region of the page is from one viewport width up: the whole
/// viewport less some pixels, or a fixed number of pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Extent {
    /// From this viewport width, in pixels.
    from: u32,
    /// Whether it grows with the viewport.
    fluid: bool,
    /// The pixels taken off the viewport when `fluid`, else the width.
    px: u32,
}

/// The width of the place a spread is drawn in, at every viewport width.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentRegion {
    /// Smallest first, the first from 0.
    extents: Vec<Extent>,
}

impl Default for ContentRegion {
    fn default() -> Self {
        Self::viewport()
    }
}

impl ContentRegion {
    /// The whole viewport: a page whose layout nobody declared.
    pub fn viewport() -> Self {
        Self::page(None, &[])
    }

    /// The main column of a page at most `max` pixels wide, beside columns
    /// that each stand `(from, width)`: `width` pixels wide from the viewport
    /// width `from`.
    pub fn page(max: Option<u32>, columns: &[(u32, u32)]) -> Self {
        let mut cuts: Vec<u32> = std::iter::once(0)
            .chain(columns.iter().map(|(from, _)| *from))
            .chain(max)
            .collect();
        cuts.sort_unstable();
        cuts.dedup();
        let extents = cuts
            .into_iter()
            .map(|from| {
                let beside: u32 = columns
                    .iter()
                    .filter(|(f, _)| *f <= from)
                    .map(|(_, width)| *width)
                    .sum();
                match max.filter(|max| *max <= from) {
                    Some(max) => Extent {
                        from,
                        fluid: false,
                        px: max.saturating_sub(beside).max(1),
                    },
                    None => Extent {
                        from,
                        fluid: true,
                        px: beside,
                    },
                }
            })
            .collect();
        Self { extents }
    }

    /// A sidebar `width` pixels wide from the viewport width `from`, and
    /// the page's own width, at most `max`, below it.
    pub fn sidebar(max: Option<u32>, from: u32, width: u32) -> Self {
        let mut extents = Self::page(max, &[]).extents;
        extents.retain(|e| e.from < from);
        extents.push(Extent {
            from,
            fluid: false,
            px: width.max(1),
        });
        Self { extents }
    }

    /// The extent at the viewport width `at`.
    fn at(&self, at: u32) -> Extent {
        self.extents
            .iter()
            .rev()
            .find(|e| e.from <= at)
            .copied()
            .unwrap_or(Extent {
                from: 0,
                fluid: true,
                px: 0,
            })
    }
}

/// The width of one cell at every viewport width: a content region and the
/// parts of it the cell and the lens layout's column take. Part of every
/// fragment cache key ([`super::plan::Context`]), as the attribute it is
/// written as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellSizes {
    /// The place the spread is drawn in.
    region: ContentRegion,
    /// Each part taken, one inside the other: `(from, fraction)`, smallest
    /// first.
    parts: Vec<Vec<(u32, Fraction)>>,
    /// The attribute, written once for every image that is read with it.
    text: Arc<str>,
}

impl Default for CellSizes {
    fn default() -> Self {
        Self::of(ContentRegion::default(), Vec::new())
    }
}

impl Serialize for CellSizes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl CellSizes {
    /// A cell of `region` whose fractions are `parts` ([`CellWidth::resolve`]).
    pub fn new(region: ContentRegion, parts: Vec<(u32, Fraction)>) -> Self {
        Self::of(region, vec![parts])
    }

    fn of(region: ContentRegion, parts: Vec<Vec<(u32, Fraction)>>) -> Self {
        let text = sizes_text(&region, &parts).into();
        Self {
            region,
            parts,
            text,
        }
    }

    /// `fraction` of this cell from the viewport width `from`, all of it
    /// below: a column of a lens layout.
    #[must_use]
    pub fn column(&self, from: u32, fraction: Fraction) -> Self {
        let mut parts = self.parts.clone();
        parts.push(vec![(0, Fraction::FULL), (from, fraction)]);
        Self::of(self.region.clone(), parts)
    }

    /// The `sizes` attribute, the widest rule first: `(min-width: 1200px)
    /// 400px, (min-width: 768px) 50.00vw, 100vw`.
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// [`CellSizes::text`] of the cell that is `parts` of `region`.
fn sizes_text(region: &ContentRegion, parts: &[Vec<(u32, Fraction)>]) -> String {
    let mut cuts: Vec<u32> = region
        .extents
        .iter()
        .map(|e| e.from)
        .chain(parts.iter().flatten().map(|(from, _)| *from))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut rules: Vec<(u32, String)> = Vec::new();
    for cut in cuts {
        let fraction = parts
            .iter()
            .filter_map(|part| part.iter().rev().find(|(from, _)| *from <= cut))
            .fold(Fraction::FULL, |whole, (_, f)| whole.of(*f));
        let width = width_text(region.at(cut), fraction);
        // A rule equal to the one below it says nothing.
        if rules.last().is_none_or(|(_, below)| *below != width) {
            rules.push((cut, width));
        }
    }
    rules
        .iter()
        .rev()
        .map(|(from, width)| match from {
            0 => width.clone(),
            px => format!("(min-width: {px}px) {width}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `fraction` of `extent` as a CSS length: rounded up where it is a width,
/// down where it is taken off one.
fn width_text(extent: Extent, fraction: Fraction) -> String {
    let px = f64::from(extent.px);
    if !extent.fluid {
        return format!("{:.0}px", fraction.times(px).ceil());
    }
    let viewport = if fraction.is_full() {
        "100vw".to_string()
    } else {
        format!("{:.2}vw", fraction.times(10_000.0).ceil() / 100.0)
    };
    let less = fraction.times(px).floor();
    if less < 1.0 {
        viewport
    } else {
        format!("calc({viewport} - {less:.0}px)")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grid() -> &'static SettingsSchema {
        crate::display::spread::find("grid").unwrap().schema()
    }

    fn settings(columns: Value) -> Map<String, Value> {
        json!({ "columns": columns }).as_object().unwrap().clone()
    }

    #[test]
    fn the_grammar_reads_its_three_forms_and_writes_them_back() {
        for value in [
            json!("1/1"),
            json!("2/3"),
            json!("1/columns"),
            json!({ "base": "1/1", "md": "1/2", "xl": "1/12" }),
        ] {
            let read = CellWidth::parse(&value, grid()).unwrap();
            assert_eq!(Value::from(read.clone()), value);
            assert_eq!(serde_json::to_value(&read).unwrap(), value);
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for value in [
            json!("100vw"),
            json!("100vw / columns"),
            json!("50%"),
            json!("calc(100vw - 20px)"),
            json!("0/3"),
            json!("4/3"),
            json!("1/13"),
            json!("1/03"),
            json!("1 / 3"),
            json!("1/2/3"),
            json!("1/gap"),
            json!("1/nothing"),
            json!("2/columns"),
            json!(""),
            json!(3),
            json!(["1/2"]),
            json!({}),
            json!({ "md": "1/2" }),
            json!({ "base": "1/1", "huge": "1/2" }),
            json!({ "base": "1/columns" }),
            json!({ "base": 1 }),
        ] {
            let refused = CellWidth::parse(&value, grid()).unwrap_err();
            assert!(refused.starts_with("cell_width"), "{value}: {refused}");
        }
    }

    #[test]
    fn the_free_text_it_replaced_keeps_its_meaning_when_stored() {
        let stored = |v: Value| CellWidth::parse_stored(&v, grid());
        assert_eq!(stored(json!("100vw")).unwrap(), CellWidth::FULL);
        let columns = CellWidth::PerSetting("columns".into());
        assert_eq!(stored(json!("100vw / columns")).unwrap(), columns);
        assert_eq!(stored(json!("100vw/columns")).unwrap(), columns);
        assert_eq!(stored(json!("1/columns")).unwrap(), columns);
        for value in [
            json!("50vw"),
            json!("100vw / gap"),
            json!("100vw / columns / 2"),
            json!("33%"),
        ] {
            assert!(stored(value).is_err());
        }
    }

    #[test]
    fn a_cell_of_an_undeclared_page_is_a_part_of_the_viewport() {
        let tokens = ThemeTokens::default();
        let width = CellWidth::PerSetting("columns".into());
        let text = |columns: Value| {
            CellSizes::new(
                ContentRegion::viewport(),
                width.resolve(&settings(columns), &tokens),
            )
            .text()
            .to_string()
        };
        assert_eq!(
            text(json!({ "base": 1, "md": 2, "lg": 3 })),
            "(min-width: 1024px) 33.34vw, (min-width: 768px) 50.00vw, 100vw"
        );
        // A breakpoint that changes nothing is left out.
        assert_eq!(
            text(json!({ "base": 2, "sm": 2, "lg": 4 })),
            "(min-width: 1024px) 25.00vw, 50.00vw"
        );
        assert_eq!(CellSizes::default().text(), "100vw");
    }

    #[test]
    fn sidebars_and_the_page_width_come_off_the_cell() {
        let tokens = ThemeTokens::default();
        let columns = settings(json!({ "base": 1, "md": 2, "lg": 3 }));
        let parts = CellWidth::PerSetting("columns".into()).resolve(&columns, &tokens);
        let sizes = |sidebars: &[(u32, u32)]| {
            CellSizes::new(ContentRegion::page(Some(1200), sidebars), parts.clone())
                .text()
                .to_string()
        };
        assert_eq!(
            sizes(&[]),
            "(min-width: 1200px) 400px, (min-width: 1024px) 33.34vw, (min-width: 768px) 50.00vw, 100vw"
        );
        assert_eq!(
            sizes(&[(769, 340)]),
            "(min-width: 1200px) 287px, (min-width: 1024px) calc(33.34vw - 113px), \
             (min-width: 769px) calc(50.00vw - 170px), (min-width: 768px) 50.00vw, 100vw"
        );
        assert_eq!(
            sizes(&[(769, 340), (1048, 340)]),
            "(min-width: 1200px) 174px, (min-width: 1048px) calc(33.34vw - 226px), \
             (min-width: 1024px) calc(33.34vw - 113px), (min-width: 769px) calc(50.00vw - 170px), \
             (min-width: 768px) 50.00vw, 100vw"
        );
    }

    #[test]
    fn a_sidebar_and_a_lens_column_narrow_the_cell() {
        let sidebar = CellSizes::new(
            ContentRegion::sidebar(Some(1200), 769, 300),
            CellWidth::FULL.resolve(&Map::new(), &ThemeTokens::default()),
        );
        assert_eq!(sidebar.text(), "(min-width: 769px) 300px, 100vw");
        assert_eq!(
            sidebar.column(769, Fraction::new(1, 3)).text(),
            "(min-width: 769px) 100px, 100vw"
        );
        // One of two columns, a third of it, on a page 1200 pixels wide.
        let half = CellSizes::new(
            ContentRegion::page(Some(1200), &[]),
            vec![(0, Fraction::new(1, 2))],
        );
        assert_eq!(
            half.column(769, Fraction::new(1, 3)).text(),
            "(min-width: 1200px) 200px, (min-width: 769px) 16.67vw, 50.00vw"
        );
    }

    #[test]
    fn a_breakpoint_the_theme_lacks_folds_into_the_next_smaller() {
        let mut tokens = ThemeTokens::default();
        tokens.breakpoints.retain(|(bp, _)| *bp == Breakpoint::Md);
        let width = CellWidth::parse(&json!({ "base": "1/1", "lg": "1/4" }), grid()).unwrap();
        assert_eq!(
            CellSizes::new(
                ContentRegion::viewport(),
                width.resolve(&Map::new(), &tokens)
            )
            .text(),
            "(min-width: 768px) 25.00vw, 100vw"
        );
    }
}
