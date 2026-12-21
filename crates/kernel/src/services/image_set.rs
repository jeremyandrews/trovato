//! Image sets: a named list of widths and formats of one image, for
//! `srcset` (`docs/design/display.md`, section 5).
//!
//! A set is stored by the image styles plugin, in its `image_set` table, and
//! read from the registry ([`super::image_style::image_set`]). Each width and
//! format of a set is an image style the kernel synthesises in memory,
//! `<set>_<width>_<format>` ([`ImageSet::effects`]), so nothing is written to
//! the `image_style` table, and the derivative route, its access check and
//! the derivative store stay as they are for every style.
//!
//! [`picture`] builds the `<picture>` an image look and the
//! `responsive_image` filter draw: one `<source>` per format before the
//! last, a `srcset` of the set's widths in each, and an `<img>` in the last
//! format with its `width` and `height`. Every address is a real derivative,
//! at the version of its effects.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::image_style::{self, Format, ImageEffect, MAX_DIMENSION};
use crate::routes::helpers::html_escape;
use crate::theme::tokens::{Breakpoint, ThemeTokens};

/// The format token that means "the original's own format".
pub const ORIGINAL: &str = "original";

/// The ratio token that keeps the original's shape.
pub const RATIO_ORIGINAL: &str = "original";

/// The set a lens or look draws when the one it names does not exist.
pub const CONTENT: &str = "content";

/// The most widths one set may list.
pub const MAX_WIDTHS: usize = 12;

/// One image set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct ImageSet {
    /// The row's id.
    pub id: Uuid,
    /// The machine name.
    pub name: String,
    /// The label shown to people.
    pub label: String,
    /// The widths, in pixels, smallest first.
    #[sqlx(json)]
    pub widths: Vec<u32>,
    /// The formats, in preference order: `avif`, `webp`, `jpeg`, `png` or
    /// `original`. The last is the `<img>`'s; each before it is a `<source>`.
    #[sqlx(json)]
    pub formats: Vec<String>,
    /// The width the `<img>`'s own `src` names, for a browser that reads
    /// no `srcset`.
    pub fallback_width: i32,
    /// `original`, or an aspect ratio token (`3:2`).
    pub ratio: String,
    /// `scale` keeps the whole picture; `crop` cuts it to the ratio around
    /// its centre.
    pub fit: String,
    /// When it was made, Unix seconds.
    pub created: i64,
    /// When it last changed, Unix seconds.
    pub changed: i64,
}

impl ImageSet {
    /// The set drawn when neither the named set nor `content` exists: the
    /// `content` seed, addressed through synthesised width styles
    /// (`w<width>_<format>`) so every address still resolves.
    pub fn builtin_content() -> Self {
        Self {
            id: Uuid::nil(),
            name: String::new(),
            label: "Content".to_string(),
            widths: vec![480, 800, 1200, 1600],
            formats: vec!["avif".to_string(), ORIGINAL.to_string()],
            fallback_width: 800,
            ratio: RATIO_ORIGINAL.to_string(),
            fit: "scale".to_string(),
            created: 0,
            changed: 0,
        }
    }

    /// The ratio as width and height parts, `None` for `original`.
    pub fn ratio_parts(&self) -> Option<(u32, u32)> {
        let (w, h) = self.ratio.split_once(':')?;
        let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
        (w > 0 && h > 0).then_some((w, h))
    }

    /// The ratio it crops to, when it crops.
    pub fn crop(&self) -> Option<(u32, u32)> {
        if self.fit == "crop" {
            self.ratio_parts()
        } else {
            None
        }
    }

    /// The height a derivative `width` wide has when the set crops: its
    /// ratio's, no more than the effects make ([`MAX_DIMENSION`]), so the
    /// `<img>`'s `height` is the derivative's own.
    fn crop_height(width: u32, (rw, rh): (u32, u32)) -> u32 {
        let height = (u64::from(width) * u64::from(rh) + u64::from(rw) / 2) / u64::from(rw);
        height.clamp(1, u64::from(MAX_DIMENSION)) as u32
    }

    /// Whether the route makes the set's derivative `width` wide: a listed
    /// width or the fallback width, never another (a set's URLs cannot be
    /// used to make any size at all).
    pub fn serves_width(&self, width: u32) -> bool {
        self.widths.contains(&width) || i64::from(width) == i64::from(self.fallback_width)
    }

    /// The effects of the set's derivative `width` wide in `format`.
    pub fn effects(&self, width: u32, format: Format) -> Vec<ImageEffect> {
        let width = width.min(MAX_DIMENSION);
        let (effect_type, height) = match self.crop() {
            Some(ratio) => (
                "crop",
                Some(Self::crop_height(width, ratio).min(MAX_DIMENSION)),
            ),
            None => ("scale", None),
        };
        vec![ImageEffect {
            effect_type: effect_type.to_string(),
            width: Some(width),
            height,
            output_format: Some(format.token().to_string()),
        }]
    }

    /// The name of the style that makes the derivative `width` wide in
    /// `format`: `<set>_<width>_<format>`, or `w<width>_<format>` for the
    /// built in fallback, which has no stored row to resolve.
    pub fn style_name(&self, width: u32, format: Format) -> String {
        if self.name.is_empty() {
            format!("w{width}_{}", format.token())
        } else {
            format!("{}_{width}_{}", self.name, format.token())
        }
    }

    /// The address of `path`'s derivative `width` wide in `format`.
    pub fn url(&self, path: &str, width: u32, format: Format) -> String {
        let effects = self.effects(width, format);
        format!(
            "/files/styles/{}/{}",
            image_style::segment(
                &self.style_name(width, format),
                &image_style::version(&effects)
            ),
            image_style::encode_path(path)
        )
    }

    /// Its formats resolved for an original of content type `mime` at
    /// `path`, in order, each once: `original` is the original's own format
    /// (JPEG for one the encoder cannot keep).
    pub fn formats_for(&self, mime: &str, path: &str) -> Vec<Format> {
        let mut out: Vec<Format> = Vec::new();
        for token in &self.formats {
            let format = if token == ORIGINAL {
                Format::of_mime(mime)
                    .or_else(|| Format::of_path(path))
                    .unwrap_or(Format::Jpeg)
            } else {
                match Format::parse(token) {
                    Some(f) => f,
                    None => continue,
                }
            };
            // A later repeat moves the format to the end: the `<img>`'s.
            out.retain(|f| *f != format);
            out.push(format);
        }
        if out.is_empty() {
            out.push(Format::of_mime(mime).unwrap_or(Format::Jpeg));
        }
        out
    }

    /// What a site builder's edit would store, refused with every reason at
    /// once, each with the form field it is about.
    pub fn validate(&self) -> Vec<(&'static str, String)> {
        let mut errors = Vec::new();
        let mut err = |field: &'static str, message: String| errors.push((field, message));
        if !is_set_name(&self.name) {
            err("name", 
                "The machine name must be lowercase letters, digits and underscores, starting with a letter."
                    .to_string(),
            );
        }
        if self.label.trim().is_empty() {
            err("label", "The label is required.".to_string());
        }
        if self.widths.is_empty() {
            err("widths", "List at least one width.".to_string());
        }
        if self.widths.len() > MAX_WIDTHS {
            err("widths", format!("List at most {MAX_WIDTHS} widths."));
        }
        if self.widths.iter().any(|w| *w == 0 || *w > MAX_DIMENSION) {
            err(
                "widths",
                format!("Every width must be 1 to {MAX_DIMENSION} pixels."),
            );
        }
        if self.formats.is_empty() {
            err("formats", "Choose at least one format.".to_string());
        }
        if self
            .formats
            .iter()
            .any(|f| f != ORIGINAL && Format::parse(f).is_none_or(|p| p.token() != f))
        {
            err(
                "formats",
                "A format must be avif, webp, jpeg, png or original.".to_string(),
            );
        }
        if self.fallback_width < 1 || self.fallback_width > MAX_DIMENSION as i32 {
            err(
                "fallback_width",
                format!("The fallback width must be 1 to {MAX_DIMENSION} pixels."),
            );
        }
        if self.ratio != RATIO_ORIGINAL
            && !crate::theme::tokens::ASPECT_RATIOS
                .iter()
                .any(|r| *r == self.ratio && *r != "auto")
        {
            err(
                "ratio",
                "The ratio must be original or one of the aspect ratios.".to_string(),
            );
        }
        if !matches!(self.fit.as_str(), "scale" | "crop") {
            err("fit", "The fit must be scale or crop.".to_string());
        }
        if self.fit == "crop" && self.ratio_parts().is_none() {
            err("fit", "A set that crops needs a ratio.".to_string());
        }
        if let Some((rw, rh)) = self.crop()
            && self
                .widths
                .iter()
                .any(|w| u64::from(*w) * u64::from(rh) > u64::from(MAX_DIMENSION) * u64::from(rw))
        {
            err(
                "widths",
                format!(
                    "A width cropped to the ratio would be taller than {MAX_DIMENSION} pixels."
                ),
            );
        }
        errors
    }

    /// The version of everything it draws with, for a fragment cache key:
    /// its change time.
    pub fn cache_version(&self) -> i64 {
        self.changed
    }
}

/// Whether `name` can be a set's machine name: a lowercase letter, then
/// lowercase letters, digits and underscores, at most 40 characters, and
/// not one the kernel synthesises (`w<digits>`).
pub fn is_set_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 40
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !(name.starts_with('w') && name[1..].bytes().all(|b| b.is_ascii_digit()))
}

/// A synthesised set style's name split into its set, width and format:
/// `card_400_avif` is `("card", 400, Avif)`. `None` for any other name. The
/// format is its canonical token (`jpeg`, never `jpg`), so one derivative has
/// one name.
pub fn split_style_name(name: &str) -> Option<(&str, u32, Format)> {
    let mut parts = name.rsplitn(3, '_');
    let format = parts.next()?;
    let width = parts.next()?;
    let set = parts.next()?;
    let format = Format::parse(format).filter(|f| f.token() == format)?;
    if width.is_empty() || !width.bytes().all(|b| b.is_ascii_digit()) || width.starts_with('0') {
        return None;
    }
    let width: u32 = width.parse().ok()?;
    if width == 0 || width > MAX_DIMENSION || !is_set_name(set) {
        return None;
    }
    Some((set, width, format))
}

/// The current address of `path` in the set width a set no longer lists:
/// for `<set>_<width>_<format>` of a set that exists, the nearest width it
/// makes at or above `width`, else its widest, in the same format. `None`
/// when `style_name` names no set's width.
pub fn nearest_url(style_name: &str, path: &str) -> Option<String> {
    let (name, width, format) = split_style_name(style_name)?;
    let set = image_style::image_set(name)?;
    let mut widths = set.widths.clone();
    widths.sort_unstable();
    let nearest = widths
        .iter()
        .copied()
        .find(|w| *w >= width)
        .or_else(|| widths.last().copied())?;
    Some(set.url(path, nearest, format))
}

/// Every stored set, from the database; none when the image styles plugin
/// has not made its table.
///
/// # Errors
///
/// When the query fails for another reason.
pub async fn list(pool: &PgPool) -> Result<Vec<ImageSet>> {
    match sqlx::query_as::<_, ImageSet>(
        "SELECT id, name, label, widths, formats, fallback_width, ratio, fit, created, changed \
         FROM image_set ORDER BY name",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => Ok(rows
            .into_iter()
            .map(|mut set| {
                set.widths.sort_unstable();
                set.widths.dedup();
                set
            })
            .collect()),
        Err(e) if image_style::is_missing_table(&e) => Ok(Vec::new()),
        Err(e) => Err(anyhow::Error::new(e).context("failed to list image sets")),
    }
}

/// The set a look draws for `name`: that set, else `content`, else the built
/// in fallback.
pub fn resolve(name: Option<&str>) -> ImageSet {
    name.filter(|n| !n.is_empty())
        .and_then(image_style::image_set)
        .or_else(|| image_style::image_set(CONTENT))
        .unwrap_or_else(ImageSet::builtin_content)
}

/// The file a picture is drawn of.
#[derive(Debug, Clone, Copy)]
pub struct PictureFile<'a> {
    /// Its place in the file store (its URI after `local://`).
    pub path: &'a str,
    /// Its content type.
    pub mime: &'a str,
    /// Its upright width, when stored.
    pub width: Option<u32>,
    /// Its upright height, when stored.
    pub height: Option<u32>,
}

impl<'a> PictureFile<'a> {
    /// The file a resolved file entry (`{path, mime, width, height}`)
    /// names; `None` without a path or an image type.
    pub fn of_entry(file: &'a serde_json::Value) -> Option<Self> {
        let mime = file.get("mime").and_then(|v| v.as_str()).unwrap_or("");
        if !mime.starts_with("image/") {
            return None;
        }
        let dim = |key: &str| {
            file.get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
        };
        Some(Self {
            path: file.get("path").and_then(|v| v.as_str())?,
            mime,
            width: dim("width"),
            height: dim("height"),
        })
    }
}

/// One `<source>` of a picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Source {
    /// Its content type, the `type` attribute.
    #[serde(rename = "type")]
    pub mime: String,
    /// Its `srcset`.
    pub srcset: String,
}

/// A `<picture>` as a template draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Picture {
    /// One `<source>` per format before the last.
    pub sources: Vec<Source>,
    /// The `<img>`'s `src`: the fallback width in the last format.
    pub src: String,
    /// The `<img>`'s `srcset`, in the last format.
    pub srcset: String,
    /// The `sizes` every `srcset` is read with.
    pub sizes: String,
    /// The `<img>`'s `width`: the fallback's width.
    pub width: Option<u32>,
    /// The `<img>`'s `height`: the fallback's height at the set's ratio, or
    /// the original's shape.
    pub height: Option<u32>,
}

/// The pixel width of the derivative `width` wide that `set` makes of
/// `file`: `width`, except where scaling to it would make an image taller
/// than [`MAX_DIMENSION`], which the scale effect fits inside that height
/// (as `image`'s `resize` does), so a `w` descriptor is the encoded width.
fn made_width(set: &ImageSet, file: &PictureFile<'_>, width: u32) -> u32 {
    match (set.crop(), file.width, file.height) {
        (None, Some(ow), Some(oh)) if ow > 0 && oh > 0 => {
            let ratio = f64::from(width) / f64::from(ow);
            if (f64::from(oh) * ratio) as u32 <= MAX_DIMENSION {
                width
            } else {
                ((f64::from(ow) * f64::from(MAX_DIMENSION) / f64::from(oh)).round() as u32).max(1)
            }
        }
        _ => width,
    }
}

/// Whether the derivative `width` wide is worth making of `file`: no wider
/// than the original (nor, when the set crops, taller), and made at that
/// width (not narrowed by the height limit).
fn fits(set: &ImageSet, file: &PictureFile<'_>, width: u32) -> bool {
    file.width.is_none_or(|ow| width <= ow)
        && match (set.crop(), file.height) {
            (Some(ratio), Some(oh)) => ImageSet::crop_height(width, ratio) <= oh,
            _ => true,
        }
        && made_width(set, file, width) == width
}

/// The widths of `set` worth making of `file` ([`fits`]), and always at
/// least the smallest.
fn useful_widths(set: &ImageSet, file: &PictureFile<'_>) -> Vec<u32> {
    let mut widths = set.widths.clone();
    widths.sort_unstable();
    widths.dedup();
    let kept: Vec<u32> = widths
        .iter()
        .copied()
        .filter(|w| fits(set, file, *w))
        .collect();
    if kept.is_empty() {
        widths.into_iter().take(1).collect()
    } else {
        kept
    }
}

/// The `<picture>` of `file` drawn through `set`, read with `sizes`.
pub fn picture(set: &ImageSet, file: &PictureFile<'_>, sizes: &str) -> Picture {
    let widths = useful_widths(set, file);
    let formats = set.formats_for(file.mime, file.path);
    let fallback = u32::try_from(set.fallback_width).unwrap_or(0);
    // The fallback is the set's fallback width when it is worth making,
    // listed or not (the route makes it either way), else the widest width
    // made below it, else the smallest.
    let src_width = if fallback > 0 && fits(set, file, fallback) {
        fallback
    } else {
        widths
            .iter()
            .copied()
            .filter(|w| *w <= fallback)
            .max()
            .or_else(|| widths.first().copied())
            .unwrap_or(fallback)
    };
    let srcset = |format: Format| {
        widths
            .iter()
            .map(|w| {
                format!(
                    "{} {}w",
                    set.url(file.path, *w, format),
                    made_width(set, file, *w)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (last, before) = formats
        .split_last()
        .map_or((Format::Jpeg, &[][..]), |(l, b)| (*l, b));
    let (width, height) = match (set.crop(), file.width, file.height) {
        (Some(ratio), _, _) => (
            Some(src_width),
            Some(ImageSet::crop_height(src_width, ratio)),
        ),
        (None, Some(ow), Some(oh)) => {
            let shown = made_width(set, file, src_width).min(ow);
            let h = ((u64::from(oh) * u64::from(shown) + u64::from(ow) / 2) / u64::from(ow.max(1)))
                .max(1) as u32;
            (Some(shown), Some(h))
        }
        _ => (None, None),
    };
    Picture {
        sources: before
            .iter()
            .map(|f| Source {
                mime: f.mime().to_string(),
                srcset: srcset(*f),
            })
            .collect(),
        src: set.url(file.path, src_width, last),
        srcset: srcset(last),
        sizes: sizes.to_string(),
        width,
        height,
    }
}

/// How an image is fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Below the fold: `loading="lazy" decoding="async"`.
    #[default]
    Lazy,
    /// The page's largest early image: `loading="eager" fetchpriority="high"`.
    Eager,
}

impl Picture {
    /// The `<picture>` element, every value escaped for its attribute.
    pub fn html(&self, alt: &str, priority: Priority, class: Option<&str>) -> String {
        let e = html_escape;
        let sizes = e(&self.sizes);
        let mut out = String::from("<picture>");
        for source in &self.sources {
            out.push_str(&format!(
                "<source type=\"{}\" srcset=\"{}\" sizes=\"{sizes}\">",
                e(&source.mime),
                e(&source.srcset)
            ));
        }
        out.push_str(&format!(
            "<img src=\"{}\" srcset=\"{}\" sizes=\"{sizes}\"",
            e(&self.src),
            e(&self.srcset)
        ));
        if let (Some(w), Some(h)) = (self.width, self.height) {
            out.push_str(&format!(" width=\"{w}\" height=\"{h}\""));
        }
        if let Some(class) = class.filter(|c| !c.is_empty()) {
            out.push_str(&format!(" class=\"{}\"", e(class)));
        }
        out.push_str(&format!(" alt=\"{}\"", e(alt)));
        out.push_str(match priority {
            Priority::Eager => " loading=\"eager\" fetchpriority=\"high\"",
            Priority::Lazy => " loading=\"lazy\" decoding=\"async\"",
        });
        out.push_str("></picture>");
        out
    }
}

/// The `responsive_image` template filter: a `<picture>` of `value` (a
/// resolved file entry, or a file's address) through the set `args` names,
/// as the filter's comment in `theme/engine.rs` describes. Empty for an
/// empty value; a plain `<img>` of the address for anything that is not an
/// image in the file store, and for every image while no server makes
/// derivatives ([`image_style::serving`]).
pub fn responsive_image(
    value: &serde_json::Value,
    args: &std::collections::HashMap<String, serde_json::Value>,
) -> String {
    let text = |key: &str| args.get(key).and_then(serde_json::Value::as_str);
    let alt = crate::content::page_meta::text_of(text("alt").unwrap_or(""));
    let priority = match text("loading") {
        Some("eager") => Priority::Eager,
        _ => Priority::Lazy,
    };
    let sizes = text("sizes")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("100vw");
    let class = text("class");

    // The file: an entry as given, or one made from a `/files/` address.
    let owned;
    let entry = match value {
        serde_json::Value::String(url) => {
            let url = url.trim();
            if url.is_empty() {
                return String::new();
            }
            // A file store address (`/files/...`) names an original by its
            // decoded path (the derivative URL encodes it again); a bare path
            // (`2026/12/photo.jpg`, the filter's older input) is one as it
            // is. Any other address, on this site or another, is drawn as it
            // is, never rewritten under `/files/styles/`.
            let path = if let Some(rest) = url.strip_prefix("/files/") {
                let rest = rest.split(['?', '#']).next().unwrap_or_default();
                urlencoding::decode(rest)
                    .ok()
                    .map(std::borrow::Cow::into_owned)
            } else if url.starts_with('/') || url.contains("://") {
                None
            } else {
                Some(url.to_string())
            };
            owned = serde_json::json!({
                "url": url,
                "path": path,
                "mime": path.as_deref().and_then(Format::of_path).map(Format::mime),
            });
            &owned
        }
        serde_json::Value::Object(_) => value,
        _ => return String::new(),
    };
    let url = entry
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let file = PictureFile::of_entry(entry).filter(|f| {
        image_style::serving()
            && crate::plugin::site_plugins::active_here("trovato_image_styles")
            && crate::routes::file::is_original_upload_path(f.path)
            && !f.path.contains("..")
    });
    let Some(file) = file else {
        if url.is_empty() {
            return String::new();
        }
        let e = html_escape;
        let loading = match priority {
            Priority::Eager => "loading=\"eager\" fetchpriority=\"high\"",
            Priority::Lazy => "loading=\"lazy\" decoding=\"async\"",
        };
        return format!("<img src=\"{}\" alt=\"{}\" {loading}>", e(url), e(&alt));
    };
    let set = match text("widths") {
        // The filter's older form: these widths, the `content` formats,
        // through synthesised styles that make any width.
        Some(widths) => {
            let mut set = ImageSet::builtin_content();
            if let Some(content) = image_style::image_set(CONTENT) {
                set.formats = content.formats;
            }
            let widths: Vec<u32> = widths
                .split(',')
                .filter_map(|w| w.trim().parse::<u32>().ok())
                .filter(|w| (1..=MAX_DIMENSION).contains(w))
                .take(MAX_WIDTHS)
                .collect();
            if !widths.is_empty() {
                set.fallback_width = widths.iter().copied().max().unwrap_or(800) as i32;
                set.widths = widths;
            }
            set
        }
        None => resolve(text("set")),
    };
    picture(&set, &file, sizes).html(&alt, priority, class)
}

/// The `sizes` value of an image in a cell `cell_widths` wide, per
/// breakpoint (as [`crate::display::spread::Spread::cell_widths`] gives
/// them), the widest breakpoint first and `base` last: `(min-width: 1024px)
/// 33.33vw, (min-width: 768px) 50.00vw, 100vw`. An image in no spread is
/// `100vw`.
pub fn sizes(cell_widths: &[(String, String)], tokens: &ThemeTokens) -> String {
    let mut rules: Vec<(u32, &str)> = Vec::new();
    let mut base = "100vw";
    for (bp, width) in cell_widths {
        match Breakpoint::parse(bp) {
            Some(Breakpoint::Base) | None => base = width.as_str(),
            Some(bp) => {
                if let Some((_, px)) = tokens.breakpoints.iter().find(|(b, _)| *b == bp) {
                    rules.push((*px, width.as_str()));
                }
            }
        }
    }
    rules.sort_by_key(|rule| std::cmp::Reverse(rule.0));
    let mut parts: Vec<String> = Vec::new();
    // A rule equal to the one below it says nothing: keep the narrowest.
    for (i, (px, width)) in rules.iter().enumerate() {
        let below = rules.get(i + 1).map_or(base, |(_, w)| *w);
        if *width != below {
            parts.push(format!("(min-width: {px}px) {width}"));
        }
    }
    parts.push(base.to_string());
    parts.join(", ")
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn set(name: &str, widths: &[u32], formats: &[&str], ratio: &str, fit: &str) -> ImageSet {
        ImageSet {
            id: Uuid::nil(),
            name: name.to_string(),
            label: name.to_string(),
            widths: widths.to_vec(),
            formats: formats.iter().map(|f| f.to_string()).collect(),
            fallback_width: 800,
            ratio: ratio.to_string(),
            fit: fit.to_string(),
            created: 0,
            changed: 0,
        }
    }

    fn jpeg(width: Option<u32>, height: Option<u32>) -> PictureFile<'static> {
        PictureFile {
            path: "2026/12/photo.jpg",
            mime: "image/jpeg",
            width,
            height,
        }
    }

    #[test]
    fn a_set_style_name_splits_back() {
        let card = set("card", &[400], &["avif"], "3:2", "crop");
        assert_eq!(card.style_name(400, Format::Avif), "card_400_avif");
        assert_eq!(
            split_style_name("card_400_avif"),
            Some(("card", 400, Format::Avif))
        );
        assert_eq!(
            split_style_name("hero_wide_1600_jpeg"),
            Some(("hero_wide", 1600, Format::Jpeg))
        );
        for bad in [
            "card_400_jpg",
            "card_0400_avif",
            "card_0_avif",
            "card_5000_avif",
            "Card_400_avif",
            "_400_avif",
            "card400_avif",
            "thumbnail",
        ] {
            assert_eq!(split_style_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_crop_set_crops_to_its_ratio_and_a_scale_set_scales() {
        let card = set("card", &[400], &["avif"], "3:2", "crop");
        let e = card.effects(400, Format::Avif);
        assert_eq!(e[0].effect_type, "crop");
        assert_eq!((e[0].width, e[0].height), (Some(400), Some(267)));
        assert_eq!(e[0].output_format.as_deref(), Some("avif"));
        let content = set("content", &[400], &["original"], "original", "scale");
        let e = content.effects(400, Format::Jpeg);
        assert_eq!(e[0].effect_type, "scale");
        assert_eq!(e[0].height, None);
        assert!(card.serves_width(400) && card.serves_width(800));
        assert!(!card.serves_width(401));
    }

    /// **Defect 1.** Every source is a derivative of the original at a
    /// style that names its format, never the original's path with an
    /// extension appended.
    #[test]
    fn a_picture_names_real_derivatives_in_each_format() {
        let card = set(
            "card",
            &[400, 800, 1200],
            &["avif", "webp", "original"],
            "3:2",
            "crop",
        );
        let p = picture(&card, &jpeg(Some(2000), Some(1500)), "100vw");
        assert_eq!(p.sources.len(), 2);
        assert_eq!(p.sources[0].mime, "image/avif");
        assert_eq!(p.sources[1].mime, "image/webp");
        let v = image_style::version(&card.effects(400, Format::Avif));
        assert!(
            p.sources[0].srcset.starts_with(&format!(
                "/files/styles/card_400_avif.{v}/2026/12/photo.jpg 400w, "
            )),
            "{}",
            p.sources[0].srcset
        );
        for url in [
            &p.src,
            &p.srcset,
            &p.sources[0].srcset,
            &p.sources[1].srcset,
        ] {
            assert!(
                !url.contains(".jpg.avif") && !url.contains(".jpg.webp"),
                "{url}"
            );
        }
        assert!(p.srcset.contains("card_1200_jpeg."), "{}", p.srcset);
        assert!(p.src.contains("/card_800_jpeg."), "{}", p.src);
        assert_eq!((p.width, p.height), (Some(800), Some(533)));
    }

    #[test]
    fn a_picture_makes_nothing_wider_than_the_original() {
        let hero = set(
            "hero",
            &[960, 1600, 2400],
            &["avif", "original"],
            "original",
            "scale",
        );
        let p = picture(&hero, &jpeg(Some(1700), Some(850)), "100vw");
        assert!(
            p.srcset.contains(" 1600w") && !p.srcset.contains(" 2400w"),
            "{}",
            p.srcset
        );
        // The fallback (800) is drawn though the set lists no 800: the route
        // makes a set's fallback width as it makes its listed ones.
        assert!(p.src.contains("/hero_800_jpeg."), "{}", p.src);
        assert_eq!((p.width, p.height), (Some(800), Some(400)));
        // A fallback wider than the original, and every width too: the
        // smallest.
        let p = picture(&hero, &jpeg(Some(700), Some(350)), "100vw");
        assert!(p.src.contains("/hero_960_jpeg."), "{}", p.src);
        // A tiny original still gets the smallest width.
        let p = picture(&hero, &jpeg(Some(100), Some(50)), "100vw");
        assert_eq!(p.srcset.matches(", ").count(), 0, "{}", p.srcset);
        // Unknown dimensions: every width, no width or height attributes.
        let p = picture(&hero, &jpeg(None, None), "100vw");
        assert!(p.srcset.contains(" 2400w"));
        assert_eq!((p.width, p.height), (None, None));
    }

    /// A fallback width the set does not list is still the `<img>`'s `src`
    /// (the width shown where `srcset` is not read).
    #[test]
    fn an_unlisted_fallback_width_is_the_src() {
        let s = set("content", &[400, 1200], &["original"], "original", "scale");
        assert!(s.serves_width(800), "the route makes it");
        let p = picture(&s, &jpeg(Some(2000), Some(1000)), "100vw");
        assert!(p.src.contains("/content_800_jpeg."), "{}", p.src);
        assert_eq!((p.width, p.height), (Some(800), Some(400)));
        assert!(!p.srcset.contains(" 800w"), "{}", p.srcset);
    }

    /// A tall original scaled to a width would pass the height limit, which
    /// the scale effect keeps by drawing it narrower: no `w` descriptor says
    /// a width the derivative does not have.
    #[test]
    fn a_tall_original_gets_no_width_the_height_limit_narrows() {
        let s = set("content", &[400, 1600], &["original"], "original", "scale");
        // 1600 wide would be 6400 high: left out; 400 is 1600 high.
        let p = picture(&s, &jpeg(Some(2000), Some(8000)), "100vw");
        assert!(p.srcset.ends_with(" 400w"), "{}", p.srcset);
        assert!(!p.srcset.contains(" 1600w"), "{}", p.srcset);
        // The fallback, 800 wide, is 3200 high: drawn at its own size.
        assert!(p.src.contains("/content_800_jpeg."), "{}", p.src);
        assert_eq!((p.width, p.height), (Some(800), Some(3200)));
        // Every width too tall: the smallest, described at the width the
        // effect makes (100 x 8000 fits 4096 high at 51 wide).
        let s = set("content", &[400], &["original"], "original", "scale");
        let p = picture(&s, &jpeg(Some(100), Some(8000)), "100vw");
        assert!(p.srcset.ends_with(" 51w"), "{}", p.srcset);
        assert_eq!(p.width, Some(51));
    }
    #[test]
    fn original_is_the_originals_format() {
        let s = set(
            "content",
            &[400],
            &["avif", "original"],
            "original",
            "scale",
        );
        let png = PictureFile {
            path: "a/logo.png",
            mime: "image/png",
            width: None,
            height: None,
        };
        assert_eq!(
            s.formats_for(png.mime, png.path),
            vec![Format::Avif, Format::Png]
        );
        let p = picture(&s, &png, "100vw");
        // The fallback width (800), in the original's format.
        assert!(p.src.contains("content_800_png."), "{}", p.src);
        assert!(p.srcset.contains("content_400_png."), "{}", p.srcset);
        // A repeated format is drawn once.
        let s = set(
            "content",
            &[400],
            &["jpeg", "original"],
            "original",
            "scale",
        );
        assert_eq!(s.formats_for("image/jpeg", "a.jpg"), vec![Format::Jpeg]);
    }

    /// A path with a space, a comma or a `#` is one address in a `srcset`.
    #[test]
    fn a_picture_encodes_the_path() {
        let s = set("content", &[400], &["original"], "original", "scale");
        let file = PictureFile {
            path: "2019/My Photo, #1.jpg",
            mime: "image/jpeg",
            width: None,
            height: None,
        };
        let p = picture(&s, &file, "100vw");
        assert!(
            p.src.ends_with("/2019/My%20Photo%2C%20%231.jpg"),
            "{}",
            p.src
        );
        assert_eq!(p.srcset.matches(' ').count(), 1, "{}", p.srcset);
    }

    #[test]
    fn the_builtin_fallback_uses_synthesised_widths() {
        let p = picture(&ImageSet::builtin_content(), &jpeg(None, None), "100vw");
        assert!(
            p.sources[0].srcset.starts_with("/files/styles/w480_avif."),
            "{}",
            p.sources[0].srcset
        );
        assert!(p.src.starts_with("/files/styles/w800_jpeg."), "{}", p.src);
    }

    #[test]
    fn picture_html_escapes_and_sets_the_priority() {
        let s = set(
            "content",
            &[400],
            &["avif", "original"],
            "original",
            "scale",
        );
        let p = picture(
            &s,
            &jpeg(Some(400), Some(300)),
            "(min-width: 768px) 50vw, 100vw",
        );
        let lazy = p.html("Tom \"&\" Jerry", Priority::Lazy, None);
        assert!(
            lazy.starts_with("<picture><source type=\"image/avif\""),
            "{lazy}"
        );
        assert!(
            lazy.contains("alt=\"Tom &quot;&amp;&quot; Jerry\""),
            "{lazy}"
        );
        assert!(
            lazy.contains("loading=\"lazy\" decoding=\"async\""),
            "{lazy}"
        );
        assert!(lazy.contains("width=\"400\" height=\"300\""), "{lazy}");
        assert_eq!(
            lazy.matches("sizes=\"(min-width: 768px) 50vw, 100vw\"")
                .count(),
            2
        );
        let eager = p.html("", Priority::Eager, Some("hero"));
        assert!(
            eager.contains("loading=\"eager\" fetchpriority=\"high\""),
            "{eager}"
        );
        assert!(!eager.contains("loading=\"lazy\""));
    }

    #[test]
    fn sizes_reads_the_cell_width_per_breakpoint() {
        let tokens = ThemeTokens::default();
        let cells = vec![
            ("base".to_string(), "100vw".to_string()),
            ("md".to_string(), "50.00vw".to_string()),
            ("lg".to_string(), "33.33vw".to_string()),
        ];
        assert_eq!(
            sizes(&cells, &tokens),
            "(min-width: 1024px) 33.33vw, (min-width: 768px) 50.00vw, 100vw"
        );
        assert_eq!(sizes(&[], &tokens), "100vw");
        // A breakpoint that changes nothing is left out.
        let same = vec![
            ("base".to_string(), "100vw".to_string()),
            ("md".to_string(), "100vw".to_string()),
        ];
        assert_eq!(sizes(&same, &tokens), "100vw");
    }

    #[test]
    fn validation_names_every_problem() {
        let good = set("card", &[400], &["avif", "original"], "3:2", "crop");
        assert!(good.validate().is_empty(), "{:?}", good.validate());
        let mut bad = set("W400", &[0], &["gif"], "7:5", "stretch");
        bad.label = " ".to_string();
        bad.fallback_width = 0;
        let fields: Vec<&str> = bad.validate().into_iter().map(|(field, _)| field).collect();
        // Each refusal names its form field, whatever its wording.
        assert_eq!(
            fields,
            [
                "name",
                "label",
                "widths",
                "formats",
                "fallback_width",
                "ratio",
                "fit"
            ],
            "{:?}",
            bad.validate()
        );
        let mut tall = set("tall", &[3000], &["original"], "2:3", "crop");
        tall.fallback_width = 400;
        assert_eq!(
            tall.validate()
                .into_iter()
                .map(|(f, _)| f)
                .collect::<Vec<_>>(),
            ["widths"]
        );
        assert!(!is_set_name("w400"));
        assert!(is_set_name("wide"));
        assert!(is_set_name("w4k_hero"));
    }
}
