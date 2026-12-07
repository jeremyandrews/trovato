//! The kernel's looks: how one field value is drawn.
//!
//! These are the looks the item page needs to draw exactly what it drew
//! before the display plan, each named after what it does and each a
//! function of a [`FieldNode`] (two of them, `compound` and
//! `record_reference_template`, draw through a theme template, in
//! [`super::draw`]). The full catalogue of `docs/design/display.md`
//! section 2 arrives with B478d.
//!
//! The kernel's own looks escape every value they print, or print text that
//! has been through its own text format, and are not sanitised again: that
//! would rewrite their markup (ammonia reserialises it) and the item page's
//! bytes with it.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::Value;
use trovato_sdk::types::FieldType;

use super::lens::{LabelPosition, field_type_name};
use super::tree::{FieldNode, LinkValue, Prepared, TelephoneValue};
use crate::settings_schema::SettingsSchema;

/// One look: its name, the field types it draws and its settings.
#[derive(Debug)]
pub struct Look {
    name: &'static str,
    accepts: &'static [&'static str],
    schema: SettingsSchema,
}

impl Look {
    /// The look's name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Whether it draws a field of `field_type`.
    pub fn accepts(&self, field_type: &FieldType) -> bool {
        self.accepts.contains(&field_type_name(field_type))
    }

    /// Its settings schema.
    pub fn schema(&self) -> &SettingsSchema {
        &self.schema
    }
}

/// `(name, field types, settings schema)` of every kernel look.
const DEFINITIONS: &[(&str, &[&str], &str)] = &[
    (
        "text_plain",
        &[
            "text",
            "integer",
            "float",
            "boolean",
            "date",
            "email",
            "category_reference",
        ],
        "",
    ),
    ("text_formatted", &["text", "text_long"], ""),
    ("link", &["link"], ""),
    ("list_label", &["list"], ""),
    ("contact_link", &["telephone"], ""),
    ("plugin_kind", &["plugin"], ""),
    ("file_link", &["file"], ""),
    (
        "record_reference_template",
        &["record_reference"],
        r#"
[[settings]]
name = "image_style"
type = "text"
max_length = 64
"#,
    ),
    ("reference_label", &["record_reference"], ""),
    (
        "reference_lens",
        &["record_reference"],
        r#"
[[settings]]
name = "lens"
type = "lens"
default = "full"
"#,
    ),
    ("blocks", &["blocks"], ""),
    ("page_builder", &["page_builder"], ""),
    ("compound", &["compound"], ""),
];

static LOOKS: LazyLock<Vec<Look>> = LazyLock::new(|| {
    DEFINITIONS
        .iter()
        .filter_map(|(name, accepts, schema)| {
            // A broken definition is disabled with an error, never a failed
            // start; a unit test keeps every kernel look loading.
            match SettingsSchema::parse(schema) {
                Ok(schema) => Some(Look {
                    name,
                    accepts,
                    schema,
                }),
                Err(e) => {
                    tracing::error!(look = %name, error = %e, "look definition refused; disabled");
                    None
                }
            }
        })
        .collect()
});

/// Every look.
pub fn all() -> &'static [Look] {
    &LOOKS
}

/// The look named `name`.
pub fn find(name: &str) -> Option<&'static Look> {
    LOOKS.iter().find(|l| l.name == name)
}

/// Every look with the field types it draws, for the settings schema's
/// `look` kind.
pub fn accepted_types() -> BTreeMap<String, Vec<String>> {
    LOOKS
        .iter()
        .map(|l| {
            (
                l.name.to_string(),
                l.accepts.iter().map(|t| (*t).to_string()).collect(),
            )
        })
        .collect()
}

/// The look a field of `field_type` is drawn with when its lens names none.
/// For the field types the item page drew by value shape (text, numbers,
/// compound, …) it is the shape's look; [`look_for_value`] picks it.
pub fn default_look_for_type(field_type: &FieldType) -> &'static str {
    match field_type {
        FieldType::Link => "link",
        FieldType::List => "list_label",
        FieldType::File => "file_link",
        FieldType::RecordReference(_) => "record_reference_template",
        FieldType::Telephone => "contact_link",
        FieldType::Plugin { .. } => "plugin_kind",
        FieldType::Blocks => "blocks",
        FieldType::PageBuilder => "page_builder",
        FieldType::Compound { .. } => "compound",
        FieldType::TextLong => "text_formatted",
        _ => "text_plain",
    }
}

/// The look a value is drawn with when its lens names none: the item page's
/// own rule, by field type and then by the value's shape. `None` draws
/// nothing (a value of no shape the page draws, or a Blocks field whose
/// value is not a list).
pub fn look_for_value(field_type: Option<&FieldType>, value: &Value) -> Option<&'static str> {
    match field_type {
        Some(FieldType::Link) => return Some("link"),
        Some(FieldType::List) => return Some("list_label"),
        Some(FieldType::File) => return Some("file_link"),
        Some(FieldType::RecordReference(_)) => return Some("record_reference_template"),
        Some(FieldType::Telephone) => return Some("contact_link"),
        Some(FieldType::Plugin { .. }) => return Some("plugin_kind"),
        Some(FieldType::Blocks) => return value.is_array().then_some("blocks"),
        Some(FieldType::PageBuilder) => return Some("page_builder"),
        _ => {}
    }
    if value.get("root").is_some() && value.get("content").is_some() {
        Some("page_builder")
    } else if value.get("sections").and_then(Value::as_array).is_some() {
        Some("compound")
    } else if value.get("value").and_then(Value::as_str).is_some() {
        Some("text_formatted")
    } else if !value.is_object() && !value.is_array() && !value.is_null() {
        Some("text_plain")
    } else {
        None
    }
}

/// HTML-escape `s` as the item page always has (`&`, `<`, `>`, `"`, `'`).
pub(crate) fn escape(s: &str) -> String {
    crate::routes::helpers::html_escape(s)
}

/// The label of a labelled look, placed as the field says: inline (`Label:`
/// before the value, the item page's markup), above, hidden, or for screen
/// readers only. `escaped` is the label already escaped. Inline and above
/// end with the separator the value follows.
fn label(node: &FieldNode, escaped: &str, separator: &str) -> String {
    match node.label_position {
        LabelPosition::Inline => {
            format!("<strong class=\"field__label\">{escaped}:</strong>{separator}")
        }
        LabelPosition::Above => format!("<div class=\"field__label\">{escaped}</div>"),
        LabelPosition::Hidden => String::new(),
        LabelPosition::VisuallyHidden => {
            format!("<strong class=\"field__label visually-hidden\">{escaped}:</strong>{separator}")
        }
    }
}

/// `text_formatted`: text through its own text format, unlabelled.
fn text_formatted(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Formatted { html } => format!(
            "<div class=\"field field-{}\">{html}</div>",
            escape(&node.field)
        ),
        _ => String::new(),
    }
}

/// `text_plain`: a plain value, labelled.
fn text_plain(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Plain { text } => format!(
            "<div class=\"field field-{}\">{}{}</div>",
            escape(&node.field),
            label(node, &crate::i18n::data_html(&node.label), " "),
            crate::i18n::data_markup(text.clone())
        ),
        _ => String::new(),
    }
}

/// One Link value: an `<a>` when its address is allowed, else its text.
fn link_html(link: &LinkValue) -> String {
    let Some(href) = &link.href else {
        return escape(&link.title);
    };
    let attrs = if link.new_tab {
        " target=\"_blank\" rel=\"noopener noreferrer\""
    } else {
        ""
    };
    format!(
        "<a href=\"{}\"{attrs}>{}</a>",
        escape(href),
        escape(&link.title)
    )
}

/// `link`: the field's links, labelled, comma separated.
fn link(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Links { links } if !links.is_empty() => format!(
            "<div class=\"field field-{}\">{}{}</div>",
            escape(&node.field),
            label(node, &escape(&node.label), " "),
            links.iter().map(link_html).collect::<Vec<_>>().join(", ")
        ),
        _ => String::new(),
    }
}

/// `plugin_kind`: the values of a field kind a plugin declares, labelled; each
/// value is the plugin's sanitised markup or the default display.
fn plugin_kind(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Formatted { html } if !html.is_empty() => format!(
            "<div class=\"field field-{}\">{}{html}</div>",
            escape(&node.field),
            label(node, &escape(&node.label), " "),
        ),
        _ => String::new(),
    }
}

/// `list_label`: the labels of a List field's keys, labelled.
fn list_label(node: &FieldNode) -> String {
    match &node.values {
        Prepared::ListLabels { text } if !text.is_empty() => format!(
            "<div class=\"field field-{}\">{}{text}</div>",
            escape(&node.field),
            label(node, &escape(&node.label), " "),
        ),
        _ => String::new(),
    }
}

/// One telephone value as a `tel:` link.
fn telephone_html(number: &TelephoneValue) -> String {
    format!(
        "<a href=\"tel:{}\">{}</a>",
        escape(&number.dial),
        escape(&number.entered)
    )
}

/// `contact_link`: telephone numbers as `tel:` links, labelled.
fn contact_link(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Telephones { numbers } if !numbers.is_empty() => format!(
            "<div class=\"field field-{}\">{}{}</div>",
            escape(&node.field),
            label(node, &escape(&node.label), " "),
            numbers
                .iter()
                .map(telephone_html)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => String::new(),
    }
}

/// A byte count as a reader says it: `512 B`, `4.2 KB`, `1.3 MB`, `2.0 GB`.
pub(crate) fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{} B", bytes.max(0));
    }
    // Precision lost past 2^53 bytes does not show at one decimal place.
    #[allow(clippy::cast_precision_loss)]
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// The HTML one resolved file (`{url, filename, mime, size, alt}`) draws
/// as: an `image/*` file as `<img loading="lazy">` with the file record's
/// alt text, or `fallback_alt` when it has none; anything else as a link
/// named by its filename, followed by its size. Every string is escaped,
/// and the ones a reader sees are marked as the site's data in marker mode,
/// as a template's print would be. `None` for an entry with no URL.
pub(crate) fn file_html(file: &Value, fallback_alt: &str) -> Option<String> {
    let url = file.get("url").and_then(|v| v.as_str())?;
    let filename = file.get("filename").and_then(|v| v.as_str()).unwrap_or(url);
    let mime = file.get("mime").and_then(|v| v.as_str()).unwrap_or("");
    if mime.starts_with("image/") {
        let alt = file
            .get("alt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or(fallback_alt);
        return Some(format!(
            "<img src=\"{}\" alt=\"{}\" loading=\"lazy\">",
            escape(url),
            crate::i18n::data_html(alt)
        ));
    }
    let size = file
        .get("size")
        .and_then(Value::as_i64)
        .map(|bytes| {
            format!(
                " <span class=\"field__file-size\">({})</span>",
                crate::i18n::data_html(&human_size(bytes))
            )
        })
        .unwrap_or_default();
    Some(format!(
        "<a href=\"{}\" type=\"{}\">{}</a>{size}",
        escape(url),
        escape(mime),
        crate::i18n::data_html(filename)
    ))
}

/// `file_link`: each file the viewer may be served, labelled; an image as
/// the image, anything else as a link with its size.
fn file_link(node: &FieldNode) -> String {
    let Prepared::Files {
        files,
        fallback_alt,
    } = &node.values
    else {
        return String::new();
    };
    let items: Vec<String> = files
        .iter()
        .filter_map(|file| file_html(file, fallback_alt))
        .map(|html| format!("<div class=\"field__item\">{html}</div>"))
        .collect();
    if items.is_empty() {
        return String::new();
    }
    format!(
        "<div class=\"field field--file field-{}\">{}{}</div>",
        escape(&node.field),
        label(node, &crate::i18n::data_html(&node.label), ""),
        items.concat()
    )
}

/// `blocks`: content blocks through the block renderer.
fn blocks(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Blocks { blocks } => format!(
            "<div class=\"field field--blocks field-{}\">{}</div>",
            escape(&node.field),
            crate::content::render_blocks(blocks)
        ),
        _ => String::new(),
    }
}

/// `page_builder`: the page builder field as it was drawn while loading.
fn page_builder(node: &FieldNode) -> String {
    match &node.values {
        Prepared::PageBuilder { html } => format!(
            "<div class=\"field field--page-builder field-{}\">{html}</div>",
            escape(&node.field)
        ),
        _ => String::new(),
    }
}

/// `reference_label` and the past-the-budget form of `reference_lens`:
/// each viewable target's title linked to its page, labelled.
fn reference_label(node: &FieldNode) -> String {
    let Prepared::Targets { targets } = &node.values else {
        return String::new();
    };
    if targets.is_empty() {
        return String::new();
    }
    let items: String = targets
        .iter()
        .map(|target| format!("<div class=\"field__item\">{}</div>", target_label(target)))
        .collect();
    format!(
        "<div class=\"field field--reference field-{}\">{}{items}</div>",
        escape(&node.field),
        label(node, &crate::i18n::data_html(&node.label), ""),
    )
}

/// A target's linked label.
fn target_label(target: &super::tree::Target) -> String {
    match target {
        super::tree::Target::Label { title, url, .. } => format!(
            "<a href=\"{}\">{}</a>",
            escape(url),
            crate::i18n::data_html(title)
        ),
        super::tree::Target::Lens { node } => format!(
            "<a href=\"{}\">{}</a>",
            escape(
                &node
                    .item_id
                    .map(|id| format!("/item/{id}"))
                    .unwrap_or_default()
            ),
            crate::i18n::data_html(&node.title)
        ),
    }
}

/// `reference_lens`: each viewable target drawn through the look's lens,
/// or as its linked label where the traversal budget stopped it.
fn reference_lens(node: &FieldNode) -> String {
    let Prepared::Targets { targets } = &node.values else {
        return String::new();
    };
    if targets.is_empty() {
        return String::new();
    }
    let items: String = targets
        .iter()
        .map(|target| match target {
            super::tree::Target::Lens { node: inner } => format!(
                "<div class=\"field__item field__item--lens lens lens--{}\">{}</div>",
                escape(&inner.lens),
                inner.html()
            ),
            label @ super::tree::Target::Label { .. } => {
                format!("<div class=\"field__item\">{}</div>", target_label(label))
            }
        })
        .collect();
    format!(
        "<div class=\"field field--reference field-{}\">{}{items}</div>",
        escape(&node.field),
        label(node, &crate::i18n::data_html(&node.label), ""),
    )
}

/// Draw `node` with a look that needs no template, `None` for the looks
/// that do (`compound`, `record_reference_template`).
pub fn draw_pure(node: &FieldNode) -> Option<String> {
    Some(match node.look.as_str() {
        "text_formatted" => text_formatted(node),
        "text_plain" => text_plain(node),
        "link" => link(node),
        "list_label" => list_label(node),
        "contact_link" => contact_link(node),
        "plugin_kind" => plugin_kind(node),
        "file_link" => file_link(node),
        "blocks" => blocks(node),
        "page_builder" => page_builder(node),
        "reference_label" => reference_label(node),
        "reference_lens" => reference_lens(node),
        "compound" | "record_reference_template" => return None,
        _ => String::new(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_kernel_look_loads() {
        assert_eq!(all().len(), DEFINITIONS.len());
    }

    #[test]
    fn every_field_type_has_a_default_look_that_draws_it() {
        for field_type in [
            FieldType::Text { max_length: None },
            FieldType::TextLong,
            FieldType::Integer,
            FieldType::Float,
            FieldType::Boolean,
            FieldType::RecordReference("page".into()),
            FieldType::CategoryReference("tags".into()),
            FieldType::File,
            FieldType::Date,
            FieldType::Email,
            FieldType::Blocks,
            FieldType::PageBuilder,
            FieldType::Link,
            FieldType::List,
            FieldType::Telephone,
            FieldType::Plugin { kind: "p:k".into() },
        ] {
            let look = find(default_look_for_type(&field_type)).unwrap();
            assert!(look.accepts(&field_type), "{field_type:?}");
        }
    }

    #[test]
    fn sizes_read_as_a_person_says_them() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(4300), "4.2 KB");
        assert_eq!(human_size(1_363_149), "1.3 MB");
        assert_eq!(human_size(2_147_483_648), "2.0 GB");
    }

    #[test]
    fn an_image_file_is_an_img_with_its_alt_text_escaped() {
        let html = file_html(
            &serde_json::json!({ "url": "/files/a.png", "mime": "image/png", "alt": "A \"b\" <c>" }),
            "Title",
        )
        .unwrap();
        assert_eq!(
            html,
            "<img src=\"/files/a.png\" alt=\"A &quot;b&quot; &lt;c&gt;\" loading=\"lazy\">"
        );
    }

    #[test]
    fn an_image_with_no_alt_text_takes_the_fallback() {
        let html = file_html(
            &serde_json::json!({ "url": "/files/a.png", "mime": "image/png" }),
            "Harbor",
        )
        .unwrap();
        assert!(html.contains("alt=\"Harbor\""), "{html}");
    }
}
