//! The values a template look draws, prepared by the plan from the stored
//! value, the item and the data loaded for it.
//!
//! Each look receives a list of plain JSON objects, one per value, already
//! formatted: text to print (escaped by the template), addresses, and in
//! two places markup (`html`): text through its own text format, trimmed
//! with its tags kept balanced, and a search excerpt the snippet renderer
//! escaped. Nothing here reads the database, a cache, the clock or a
//! plugin.

use serde_json::{Map, Value, json};
use trovato_sdk::types::FieldDefinition;

use super::format::{self, Unit};
use super::plan::{DisplayInput, ItemData};
use super::tree::Prepared;
use crate::content::FilterPipeline;
use crate::content::field_value::form_values;

/// A setting's text, `fallback` when unset.
fn text_setting<'a>(settings: &'a Map<String, Value>, key: &str, fallback: &'a str) -> &'a str {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or(fallback)
}

/// A setting's whole number, `fallback` when unset.
fn int_setting(settings: &Map<String, Value>, key: &str, fallback: i64) -> i64 {
    settings
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(fallback)
}

/// A setting's flag, `fallback` when unset.
fn bool_setting(settings: &Map<String, Value>, key: &str, fallback: bool) -> bool {
    settings
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(fallback)
}

/// The address of `item`: its alias when the listing resolved one, else
/// `/item/<id>`; empty for an unsaved item.
pub fn item_url(item: &ItemData) -> String {
    item.meta
        .url
        .clone()
        .or_else(|| item.id.map(|id| format!("/item/{id}")))
        .unwrap_or_default()
}

/// The text of one stored text value (`"…"` or `{value: "…"}`), `None` for
/// any other shape.
pub(crate) fn stored_text(value: &Value) -> Option<String> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// One stored long text value through its own text format.
pub(crate) fn formatted(value: &Value) -> Option<String> {
    let inner = value.get("value").unwrap_or(value);
    let text = inner.as_str()?;
    let format = value
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("plain_text");
    Some(FilterPipeline::for_format(format).process(text))
}

/// A stored caption through its text format; `None` when the stored text is
/// blank (a lone newline would otherwise format to a visible `<br>`).
pub(crate) fn caption(value: &Value) -> Option<String> {
    let inner = value.get("value").unwrap_or(value);
    if inner.as_str()?.trim().is_empty() {
        return None;
    }
    formatted(value).filter(|html| !html.trim().is_empty())
}

/// A stored number.
fn number(value: &Value) -> Option<f64> {
    let inner = value.get("value").unwrap_or(value);
    inner
        .as_f64()
        .or_else(|| inner.as_str().and_then(|s| s.trim().parse().ok()))
}

/// A stored whole number, exactly: JSON integers beyond 2^53 lose digits
/// as a float.
fn integer(value: &Value) -> Option<i128> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A stored flag.
fn flag(value: &Value) -> Option<bool> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_i64().map(|n| n != 0),
        Value::String(s) => match s.as_str() {
            "1" | "true" | "on" | "yes" => Some(true),
            "0" | "false" | "off" | "no" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The trim settings of a trimming look.
fn trim_settings(settings: &Map<String, Value>) -> (usize, Unit, String) {
    let length = usize::try_from(int_setting(settings, "length", 200)).unwrap_or(200);
    let unit = Unit::named(text_setting(settings, "unit", "characters"));
    let ellipsis = text_setting(settings, "ellipsis", "…").to_string();
    (length, unit, ellipsis)
}

/// The stored value of another field of the item a look reads (a summary,
/// a range's end, a caption): only when the viewer may see that field.
pub(crate) fn sibling<'a>(
    input: &'a DisplayInput<'_>,
    settings: &Map<String, Value>,
    key: &str,
) -> Option<&'a Value> {
    let name = settings.get(key).and_then(Value::as_str)?;
    if !input.visibility.allows(name) {
        return None;
    }
    input.item.fields.get(name)
}

/// The `sizes` of an `image_gallery` thumbnail: its grid's cells are
/// `minmax(8rem, 1fr)` (`static/css/base.css`, `.look-gallery`), so one is
/// rarely wider than 12rem.
const GALLERY_THUMBNAIL_SIZES: &str = "12rem";

/// The image set a lens draws its images with when the look names none:
/// `card` in a card, `hero` in a hero, `thumbnail` in the short lenses,
/// `content` everywhere else (`docs/design/display.md`, sections 3 and 5).
pub(crate) fn lens_image_set(lens: &str) -> &'static str {
    match lens {
        super::lens::CARD => "card",
        super::lens::HERO => "hero",
        super::lens::COMPACT | super::lens::SEARCH_RESULT => "thumbnail",
        _ => crate::services::image_set::CONTENT,
    }
}

/// The image files of `values` the viewer may be served, each
/// `{url, src, picture, width, height, alt, file, mime, href, lightbox,
/// eager, high_priority}`: `picture` the image set's `<picture>` when the
/// image styles plugin serves derivatives, `src` what a single `<img>`
/// draws, `width` and `height` its size.
fn images(
    input: &DisplayInput<'_>,
    values: &[Value],
    settings: &Map<String, Value>,
    sizes: &str,
) -> Vec<Value> {
    let link = text_setting(settings, "link", "nothing");
    let item_href = item_url(input.item);
    let card = input.card_link();
    // Every image of a hero is the page's first and largest; any other is
    // fetched lazily unless its look asks otherwise, or the plan marks it
    // the page's first ([`super::plan::plan_display`]).
    let hero = input.lens.lens == super::lens::HERO;
    let eager = hero || text_setting(settings, "loading", "lazy") == "eager";
    let high_priority = hero || bool_setting(settings, "high_priority", false);
    values
        .iter()
        .flat_map(|v| crate::content::file_refs::file_field_values(Some(v)))
        .filter_map(|id| input.support.files.get(&id))
        .filter(|file| {
            file.get("mime")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("image/"))
        })
        .map(|file| {
            let url = file.get("url").and_then(Value::as_str).unwrap_or_default();
            let href = match link {
                "item" if !item_href.is_empty() && !card => Value::String(item_href.clone()),
                "file" | "lightbox" => Value::String(url.to_string()),
                _ => Value::Null,
            };
            // A file without alt text is decorative (`alt=""`), except when
            // the image is a link's only content: the link then needs a
            // name, and the item's title is the best one there is. A media item
            // marked decorative stays so: the title names the link beside it.
            let words = file.get("alt").and_then(Value::as_str).map(str::trim);
            let decorative = file.get("source").is_some() && words == Some("");
            let alt = words
                .filter(|a| !a.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if href.is_null() || decorative {
                        String::new()
                    } else {
                        input.item.title.clone()
                    }
                });
            // Two items may show one photo: a link to the item is named by
            // its title too, after what the photo shows.
            let item_title =
                ((link == "item" || decorative) && !href.is_null() && alt != input.item.title)
                    .then(|| input.item.title.clone());
            // The image set's picture, or the named style's derivative,
            // only when there is something to serve them; otherwise the
            // original file alone (`docs/design/display.md`, "Without the
            // image styles plugin").
            let style = text_setting(settings, "image_style", "");
            let set_name = text_setting(settings, "image_set", "");
            let serving = input.support.image_styles;
            let picture = (serving && (style.is_empty() || !set_name.is_empty()))
                .then(|| crate::services::image_set::PictureFile::of_entry(file))
                .flatten()
                .map(|f| {
                    let set = crate::services::image_set::resolve(Some(if set_name.is_empty() {
                        lens_image_set(&input.lens.lens)
                    } else {
                        set_name
                    }));
                    let drawn = crate::services::image_set::picture(&set, &f, sizes);
                    (set.name, drawn)
                });
            let (set_name, picture) = match picture {
                Some((name, p)) => (name, Some(p)),
                None => (String::new(), None),
            };
            let src = match &picture {
                Some(p) => p.src.clone(),
                None if serving && !style.is_empty() => {
                    crate::services::image_style::style_url_for_entry(file, Some(style))
                }
                None => url.to_string(),
            };
            let (width, height) = match &picture {
                Some(p) => (p.width.map(Value::from), p.height.map(Value::from)),
                // A named style's derivative has the style's size, which only its
                // effects know: no size rather than the original's wrong one.
                None if serving && !style.is_empty() => (None, None),
                None => (
                    file.get("width").cloned().filter(|v| !v.is_null()),
                    file.get("height").cloned().filter(|v| !v.is_null()),
                ),
            };
            json!({
                "url": url,
                "src": src,
                "picture": picture,
                "set": set_name,
                "item_title": item_title,
                "width": width,
                "height": height,
                "alt": alt,
                "file": file,
                "mime": file.get("mime").cloned().unwrap_or(Value::Null),
                "href": href,
                "lightbox": link == "lightbox",
                "eager": eager,
                "high_priority": high_priority,
            })
        })
        .collect()
}

/// The media items of `values` the viewer may see, for the `media` look, each
/// by its `kind`: an `image` as [`images`] prepares it, `audio`, `video`, or
/// `link` for a document and a remote video.
fn media(
    input: &DisplayInput<'_>,
    field: &str,
    settings: &Map<String, Value>,
    values: &[Value],
) -> Vec<Value> {
    values
        .iter()
        .flat_map(|v| crate::content::file_refs::uuid_values(Some(v)))
        .filter_map(|id| Some((id, input.support.files.get(&id)?)))
        .filter_map(|(id, media)| {
            let text = |key: &str| media.get(key).and_then(Value::as_str).filter(|t| !t.is_empty());
            let mime = text("mime").unwrap_or_default();
            if mime.starts_with("image/") {
                let id = Value::String(id.to_string());
                let mut image = images(input, &[id], settings, input.context.image_sizes()).pop()?;
                image["kind"] = "image".into();
                return Some(image);
            }
            let kind = match mime.split('/').next() {
                Some("audio") => "audio",
                Some("video") => "video",
                _ => "link",
            };
            let transcript = media.get("transcript").and_then(caption);
            // Unique on a page that shows the media item on several items.
            let place = input.item.id.unwrap_or_default();
            Some(json!({
                "kind": kind,
                "url": text("url")?,
                "mime": mime,
                "name": text("name").or_else(|| text("filename"))?,
                "size_text": media.get("size").and_then(Value::as_i64).map(super::looks::human_size),
                "transcript_id": transcript.as_ref().map(|_| format!("transcript-{place}-{field}-{id}")),
                "html": transcript,
            }))
        })
        .collect()
}

/// The values `look` draws for one field of `input.item`, `values` being
/// the stored values after the field's `values` setting cut them, `value`
/// the whole stored value. `None` for a look this module does not prepare.
pub fn prepare(
    input: &DisplayInput<'_>,
    look: &str,
    settings: &Map<String, Value>,
    definition: Option<&FieldDefinition>,
    values: &[Value],
) -> Option<Prepared> {
    // An image look on a `Media` field draws through the field's image style
    // unless the look chooses for itself.
    let styled = definition
        .and_then(crate::content::media_field::image_style)
        .filter(|_| definition.is_some_and(crate::content::media_field::is_media_field))
        // One deleted since draws as a field with no style of its own.
        .filter(|style| crate::services::image_style::resolve(style).is_some())
        .filter(|_| {
            text_setting(settings, "image_style", "").is_empty()
                && text_setting(settings, "image_set", "").is_empty()
        })
        .map(|style| {
            let mut settings = settings.clone();
            settings.insert("image_style".into(), style.into());
            settings
        });
    let settings = styled.as_ref().unwrap_or(settings);
    let field = definition.map_or("", |d| d.field_name.as_str());
    let locale = input.locale;
    let item = input.item;
    let support = input.support;
    let each = |f: &dyn Fn(&Value) -> Option<Value>| -> Vec<Value> {
        values.iter().filter_map(f).collect()
    };
    let out: Vec<Value> = match look {
        "text_trimmed" => {
            let (length, unit, ellipsis) = trim_settings(settings);
            let show_more = bool_setting(settings, "show_more", false);
            each(&|v| {
                let text = stored_text(v)?;
                let (cut, trimmed) = format::trim_text(&text, length, unit, &ellipsis);
                Some(json!({
                    "text": cut,
                    "trimmed": trimmed,
                    "full": if trimmed && show_more { Value::String(text) } else { Value::Null },
                }))
            })
        }
        "text_linked" => {
            let href = (!input.card_link()).then(|| item_url(item));
            each(&|v| Some(json!({ "text": stored_text(v)?, "href": href, "title": item.title })))
        }
        "text_trimmed_formatted" => {
            let (length, unit, ellipsis) = trim_settings(settings);
            each(&|v| {
                let html = formatted(v)?;
                Some(json!({ "html": format::trim_html(&html, length, unit, &ellipsis).0 }))
            })
        }
        "text_summary_or_trimmed" => {
            let (length, unit, ellipsis) = trim_settings(settings);
            let plain = bool_setting(settings, "plain", false);
            let escape = crate::routes::helpers::html_escape;
            let plain_text = crate::content::page_meta::plain_text;
            // A value with a text format goes through it; one without is
            // the text as stored, its tags stripped when drawn as plain
            // text (as feeds always read it) and escaped otherwise.
            let as_plain = |v: &Value| -> Option<String> {
                match v.get("format") {
                    Some(_) => formatted(v).map(|html| plain_text(&html)),
                    None => stored_text(v).map(|text| plain_text(&text)),
                }
            };
            let as_html = |v: &Value| -> Option<String> {
                match v.get("format") {
                    Some(_) => formatted(v),
                    None => stored_text(v).map(|text| escape(&text)),
                }
            };
            let summary = sibling(input, settings, "summary_field")
                .and_then(|v| if plain { as_plain(v).map(|t| escape(t.trim())) } else { as_html(v) })
                .filter(|html| !plain_text(html).trim().is_empty());
            let html = match summary {
                Some(html) => html,
                None => match values.first() {
                    Some(v) if plain => match as_plain(v) {
                        Some(text) => escape(&format::trim_text(text.trim(), length, unit, &ellipsis).0),
                        None => return Some(Prepared::Values { values: Vec::new() }),
                    },
                    Some(v) => match as_html(v) {
                        Some(html) => format::trim_html(&html, length, unit, &ellipsis).0,
                        None => return Some(Prepared::Values { values: Vec::new() }),
                    },
                    None => return Some(Prepared::Values { values: Vec::new() }),
                },
            };
            if plain_text(&html).trim().is_empty() {
                Vec::new()
            } else {
                vec![json!({ "html": html })]
            }
        }
        "number" => {
            let scale = settings.get("scale").and_then(Value::as_u64).map(|s| s as u32);
            let thousands = bool_setting(settings, "thousands", true);
            let prefix = text_setting(settings, "prefix", "");
            let suffix = text_setting(settings, "suffix", "");
            each(&|v| {
                // An integer shown without decimals keeps every digit.
                let text = match integer(v) {
                    Some(i) if scale.unwrap_or(0) == 0 => format::integer(i, thousands, locale),
                    _ => format::number(number(v)?, scale, thousands, locale),
                };
                Some(json!({ "text": format!("{prefix}{text}{suffix}") }))
            })
        }
        "number_compact" => {
            let scale = u32::try_from(int_setting(settings, "scale", 1)).unwrap_or(1);
            each(&|v| Some(json!({ "text": format::compact(number(v)?, scale, locale) })))
        }
        "percent" => {
            let scale = u32::try_from(int_setting(settings, "scale", 0)).unwrap_or(0);
            let fraction = bool_setting(settings, "fraction", true);
            each(&|v| Some(json!({ "text": format::percent(number(v)?, scale, fraction, locale) })))
        }
        "currency" => {
            let scale = u32::try_from(int_setting(settings, "scale", 2)).unwrap_or(2);
            let code = text_setting(settings, "currency", "USD");
            let symbol = text_setting(settings, "display", "symbol") == "symbol";
            each(&|v| Some(json!({ "text": format::currency(number(v)?, code, scale, symbol, locale) })))
        }
        "boolean_label" | "boolean_icon" | "boolean_if_true" => {
            let yes = text_setting(settings, "true_label", "Yes");
            let no = text_setting(settings, "false_label", "No");
            let only_true = look == "boolean_if_true";
            each(&|v| {
                let b = flag(v)?;
                if only_true && !b {
                    return None;
                }
                Some(json!({ "value": b, "text": if b { yes } else { no } }))
            })
        }
        "date" | "date_custom" | "date_iso" | "date_badge" | "date_relative" => {
            let preset = text_setting(settings, "preset", "medium");
            let pattern = text_setting(settings, "pattern", "YYYY-MM-DD");
            let granularity = text_setting(settings, "granularity", "minutes");
            each(&|v| {
                let (date, has_time) = format::parse_date(v)?;
                let datetime = format::iso(date, has_time);
                Some(match look {
                    "date_custom" => json!({ "text": format::custom(date, pattern, locale), "datetime": datetime }),
                    "date_iso" => json!({ "text": datetime, "datetime": datetime }),
                    "date_badge" => {
                        let month = crate::theme::localized_month_name(chrono::Datelike::month(&date), locale);
                        json!({
                            "day": chrono::Datelike::day(&date),
                            "month": month.chars().take(3).collect::<String>(),
                            "year": chrono::Datelike::year(&date),
                            "text": format::preset(date, "long", locale),
                            "datetime": datetime,
                        })
                    }
                    "date_relative" => {
                        let (count, unit, future) = format::relative(date, input.context.now, granularity);
                        json!({
                            "count": count,
                            "unit": unit,
                            "future": future,
                            "text": format::preset(date, "long_time", locale),
                            "datetime": datetime,
                        })
                    }
                    _ => json!({ "text": format::preset(date, preset, locale), "datetime": datetime }),
                })
            })
        }
        // A DateTime is drawn in its own zone, with the zone's abbreviation;
        // the template reads `value`, `zone` and `utc` beside the `text`.
        "datetime" => each(&|v| {
            let text = crate::content::datetime::display_localized(v, locale)?;
            Some(json!({
                "text": text,
                "value": v.get("value"),
                "zone": v.get("zone"),
                "utc": v.get("utc"),
            }))
        }),
        "date_range" => {
            let preset = text_setting(settings, "preset", "medium");
            let collapse = bool_setting(settings, "collapse_same_day", true);
            let end = sibling(input, settings, "end_field").and_then(format::parse_date);
            each(&|v| {
                let (start, start_time) = format::parse_date(v)?;
                let start_text = format::preset(start, preset, locale);
                let (end_text, end_datetime, same_day) = match end {
                    Some((end, end_time)) => (
                        Value::String(format::preset(end, preset, locale)),
                        Value::String(format::iso(end, end_time)),
                        start.date_naive() == end.date_naive(),
                    ),
                    None => (Value::Null, Value::Null, true),
                };
                Some(json!({
                    "start_text": start_text,
                    "start_datetime": format::iso(start, start_time),
                    "end_text": if collapse && same_day { Value::Null } else { end_text },
                    "end_datetime": end_datetime,
                }))
            })
        }
        "contact_plain" => each(&|v| Some(json!({ "text": stored_text(v)? }))),
        "link_button" | "link_url" => {
            let new_tab = text_setting(settings, "new_tab", "as_stored");
            let linked = look == "link_button" || bool_setting(settings, "linked", false);
            each(&|v| {
                let uri = v.get("uri").and_then(Value::as_str)?;
                let title = v.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or(uri);
                let allowed = crate::content::field_value::is_valid_link_uri(uri);
                let href = (allowed && linked).then(|| {
                    support.link_aliases.get(uri).cloned().unwrap_or_else(|| uri.to_string())
                });
                let tab = match new_tab {
                    "always" => true,
                    "never" => false,
                    _ => v.get("new_tab").and_then(Value::as_bool).unwrap_or(false),
                };
                Some(json!({ "href": href, "text": if look == "link_url" { uri } else { title }, "new_tab": tab }))
            })
        }
        "list_key" | "list_chips" => each(&|v| {
            let key = v.as_str()?;
            let label = definition
                .and_then(|d| crate::content::field_value::list_label_for(d, key))
                .unwrap_or(key);
            Some(json!({ "text": if look == "list_key" { key } else { label } }))
        }),
        "file_table" => {
            let files: Vec<Value> = values
                .iter()
                .flat_map(|v| crate::content::file_refs::file_field_values(Some(v)))
                .filter_map(|id| support.files.get(&id))
                // A remote media item has an address and no file.
                .filter(|file| file.get("filename").is_some_and(Value::is_string))
                .map(|file| {
                    let mut file = file.clone();
                    if let Some(size) = file.get("size").and_then(Value::as_i64) {
                        file["size_text"] = Value::String(super::looks::human_size(size));
                    }
                    file
                })
                .collect();
            if files.is_empty() { Vec::new() } else { vec![json!({ "files": files })] }
        }
        "media_player" => {
            let files: Vec<&Value> = values
                .iter()
                .flat_map(|v| crate::content::file_refs::file_field_values(Some(v)))
                .filter_map(|id| support.files.get(&id))
                .collect();
            let mime = |f: &Value| f.get("mime").and_then(Value::as_str).unwrap_or_default().to_string();
            // A WebVTT file beside the media is its captions.
            let captions: Vec<Value> = files
                .iter()
                .filter(|f| mime(f) == "text/vtt")
                .map(|f| json!({ "url": f.get("url"), "label": f.get("filename") }))
                .collect();
            files
                .iter()
                .filter_map(|f| {
                    let m = mime(f);
                    let kind = if m.starts_with("audio/") {
                        "audio"
                    } else if m.starts_with("video/") {
                        "video"
                    } else {
                        return None;
                    };
                    Some(json!({ "url": f.get("url"), "mime": m, "kind": kind, "filename": f.get("filename"), "captions": captions }))
                })
                .collect()
        }
        "media" => media(input, field, settings, values),
        "image" | "image_background" | "image_url" => {
            let caption = sibling(input, settings, "caption_field").and_then(stored_text);
            images(input, values, settings, input.context.image_sizes())
                .into_iter()
                .map(|mut image| {
                    if let Some(caption) = &caption {
                        image["caption"] = Value::String(crate::content::page_meta::plain_text(caption));
                    }
                    image
                })
                .collect()
        }
        "image_carousel" | "image_gallery" => {
            let mut gallery_settings = settings.clone();
            gallery_settings.insert("link".into(), Value::String("lightbox".into()));
            // A gallery's thumbnails are a grid of small cells (`.look-gallery`,
            // at least 8rem); a carousel's slides fill the field.
            let sizes = if look == "image_gallery" {
                GALLERY_THUMBNAIL_SIZES
            } else {
                input.context.image_sizes()
            };
            let images = images(input, values, &gallery_settings, sizes);
            if images.is_empty() { Vec::new() } else { vec![json!({ "images": images })] }
        }
        "open_in_maps" => super::maps::prepare(input, settings, values),
        "map" => super::map::prepare(input, settings, values),
        "reference_id" | "reference_chips" => values
            .iter()
            .flat_map(|v| crate::content::file_refs::uuid_values(Some(v)))
            // Only a target the viewer may view was loaded.
            .filter_map(|id| support.items.get(&id))
            .map(|target| {
                json!({
                    "id": target.id,
                    // `reference_id` prints the id, `reference_chips` the title.
                    "text": if look == "reference_id" {
                        target.id.map(|id| id.to_string()).unwrap_or_default()
                    } else {
                        target.title.clone()
                    },
                    "href": item_url(target),
                })
            })
            .collect(),
        "category_label" | "category_link" | "category_chip" | "category_trail" => values
            .iter()
            .flat_map(|v| crate::content::file_refs::uuid_values(Some(v)))
            .filter_map(|id| support.terms.get(&id))
            .map(|term| {
                json!({
                    "text": term.label,
                    "href": term.url,
                    "trail": term.trail.iter().map(|t| json!({ "text": t.label, "href": t.url })).collect::<Vec<_>>(),
                })
            })
            .collect(),
        "title" => vec![json!({ "text": item.title, "href": item_url(item), "card_link": input.card_link() })],
        "author" => match &item.meta.author {
            Some(author) => vec![json!({ "name": author.name, "href": author.url })],
            None => Vec::new(),
        },
        "read_more" => {
            let href = item_url(item);
            // A card that is one link has its title for it.
            if href.is_empty() || input.card_link() {
                Vec::new()
            } else {
                vec![json!({ "text": text_setting(settings, "text", "Read more"), "href": href, "title": item.title })]
            }
        }
        "excerpt" => match &item.meta.excerpt {
            Some(html) if !html.is_empty() => vec![json!({ "html": html })],
            _ => Vec::new(),
        },
        // A plugin's look draws each value as plain text with the item's
        // address, the one shape the kernel prepares for a look it does not
        // know: never stored markup (`docs/design/display.md`, section 8).
        _ if super::looks::find(look).is_some_and(|l| l.plugin().is_some()) => {
            let href = item_url(item);
            each(&|v| Some(json!({ "text": stored_text(v)?, "href": href })))
        }
        _ => return None,
    };
    Some(Prepared::Values { values: out })
}

/// The value a pseudo field of `item` holds, for the looks that read a
/// stored value (`text_plain`, `text_trimmed`, the date looks); `None` when
/// the item has none.
pub fn pseudo_value(item: &ItemData, name: &str) -> Option<Value> {
    match name {
        "title" => Some(Value::String(item.title.clone())),
        "created" => item.meta.created.map(Value::from),
        "changed" => item.meta.changed.map(Value::from),
        "type" => Some(Value::String(
            item.meta
                .type_label
                .clone()
                .unwrap_or_else(|| item.item_type.clone()),
        )),
        // Drawn from the item itself by their own looks.
        "author" => item
            .meta
            .author
            .as_ref()
            .map(|a| Value::String(a.name.clone())),
        "read_more" | "excerpt" => Some(Value::Bool(true)),
        _ => None,
    }
}

/// The label of a pseudo field, in the page's language.
pub fn pseudo_label(name: &str) -> String {
    let source = match name {
        "title" => "Title",
        "created" => "Created",
        "changed" => "Updated",
        "author" => "Author",
        "type" => "Type",
        "read_more" => "Read more",
        _ => "Excerpt",
    };
    crate::i18n::text(source, &[])
}

/// Stored values of one field, one per value: a list's entries, or the
/// value itself.
pub fn values_of(value: &Value) -> Vec<Value> {
    form_values(Some(value)).into_iter().cloned().collect()
}

#[cfg(test)]
mod caption_tests {
    use super::caption;
    use serde_json::json;

    #[test]
    fn a_caption_of_only_whitespace_is_none_even_in_plain_text() {
        assert_eq!(caption(&json!("\n")), None);
        assert_eq!(
            caption(&json!({ "value": " \n ", "format": "plain_text" })),
            None
        );
        assert!(caption(&json!("Harbor")).is_some());
    }
}
