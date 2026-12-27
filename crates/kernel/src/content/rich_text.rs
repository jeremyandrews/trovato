//! The rich text editor of a long text field (`editor/rich-text`): which
//! fields have it, and what the page tells it.
//!
//! The editor only changes how a person writes HTML. What is stored and how
//! it is filtered when shown (`content::filter`) is the same with it and
//! without it, and without JavaScript the field is the `textarea` it was.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::json;
use trovato_sdk::types::{FieldDefinition, FieldType};

use super::text_format::{self, FilterKind};
use crate::form::FormElement;
use crate::i18n::UiMessage;
use crate::services::locale::LocaleService;

/// The `settings` key of a long text field that says how people edit it. A
/// field without it is edited as plain text.
pub const SETTING: &str = "editor";
/// Edited in the rich text editor.
pub const RICH_TEXT: &str = "rich_text";
/// Edited in a plain text box.
pub const PLAIN: &str = "plain";

/// The `textarea` attribute the editor's script looks for.
pub const ATTRIBUTE: &str = "data-rich-text";

/// How people edit `field`: [`RICH_TEXT`] or [`PLAIN`].
pub fn editor_of(field: &FieldDefinition) -> &'static str {
    let rich = matches!(field.field_type, FieldType::TextLong)
        && field.settings.get(SETTING).and_then(|v| v.as_str()) == Some(RICH_TEXT);
    if rich { RICH_TEXT } else { PLAIN }
}

/// The format a stored long text is kept in where the form has no format
/// select (a value of several, a translation): its own, and plain text when it
/// names none, as it is stored and shown.
pub fn format_without_select(value: Option<&serde_json::Value>) -> String {
    value.filter(|v| !v.is_null()).map_or_else(
        || text_format::PLAIN_TEXT.to_string(),
        |v| super::field_value::form_format(Some(v)),
    )
}

/// `element`, the `textarea` of `field`, with what the editor needs when the
/// field is edited in it: the formats among the stored ones that `offered`
/// answers `true` to, which must be ones the viewer may use. With none of
/// them there is nothing to edit in, and `element` is returned as it is.
pub fn attach(
    element: FormElement,
    field: &FieldDefinition,
    offered: impl Fn(&str) -> bool,
) -> FormElement {
    if editor_of(field) != RICH_TEXT {
        return element;
    }
    let formats: BTreeMap<String, serde_json::Value> = text_format::all()
        .iter()
        .filter(|format| offered(&format.format))
        .map(|format| {
            let mut declared = json!({ "filter": format.filter.as_str() });
            if format.filter == FilterKind::Html {
                let mut attributes = format.allowed_attributes.clone();
                attributes.insert(
                    "*".to_string(),
                    super::filter::GENERIC_ATTRIBUTES
                        .iter()
                        .map(|name| (*name).to_string())
                        .collect(),
                );
                declared["tags"] = json!(format.allowed_tags);
                declared["attributes"] = json!(attributes);
            }
            if format.convert_newlines {
                declared["newlines"] = json!(true);
            }
            (format.format.clone(), declared)
        })
        .collect();
    if formats.is_empty() {
        return element;
    }
    element
        .attribute(ATTRIBUTE, field.label.clone())
        .attribute("data-formats", json!(formats).to_string())
}

/// The editor's words, by the key its script reads them with.
fn strings() -> [(&'static str, UiMessage); 23] {
    [
        ("toolbar", UiMessage::new("Formatting for {label}")),
        ("bold", UiMessage::new("Bold")),
        ("italic", UiMessage::new("Italic")),
        ("strike", UiMessage::new("Strikethrough")),
        ("code", UiMessage::new("Code")),
        ("h2", UiMessage::new("Heading 2")),
        ("h3", UiMessage::new("Heading 3")),
        ("h4", UiMessage::new("Heading 4")),
        ("ul", UiMessage::new("Bulleted list")),
        ("ol", UiMessage::new("Numbered list")),
        ("quote", UiMessage::new("Quote")),
        ("br", UiMessage::new("Line break")),
        ("hr", UiMessage::new("Horizontal line")),
        ("link", UiMessage::new("Link")),
        ("address", UiMessage::new("Address")),
        ("new_tab", UiMessage::new("Open in a new tab")),
        ("save_link", UiMessage::new("Save link")),
        ("remove_link", UiMessage::new("Remove link")),
        ("cancel", UiMessage::new("Cancel")),
        ("no_address", UiMessage::new("Enter an address.")),
        (
            "bad_address",
            UiMessage::new(
                "This address cannot be used. Enter a web address, an email address starting with mailto:, or a path on this site.",
            ),
        ),
        (
            "lost",
            UiMessage::new(
                "This text uses HTML the rich text editor cannot keep, so it is edited as plain HTML.",
            ),
        ),
        (
            "plain",
            UiMessage::new("This format is edited as plain text."),
        ),
    ]
}

/// The Tera function `rich_text_strings()`: the editor's words in the
/// language of the page, as JSON for its `data-strings` attribute. A template
/// function rather than an attribute of the element because the language is
/// known where the page is rendered, on admin and front end pages alike.
pub struct StringsFunction {
    locale: Option<Arc<LocaleService>>,
}

impl StringsFunction {
    /// The function, translating through `locale`.
    pub fn new(locale: Option<Arc<LocaleService>>) -> Self {
        Self { locale }
    }
}

impl tera::Function for StringsFunction {
    fn call(&self, _args: &HashMap<String, tera::Value>) -> tera::Result<tera::Value> {
        let lang = crate::i18n::current_language().unwrap_or_else(|| "en".to_string());
        let words: BTreeMap<&str, String> = strings()
            .iter()
            .map(|(key, message)| (*key, message.text(self.locale.as_deref(), &lang)))
            .collect();
        Ok(tera::Value::String(json!(words).to_string()))
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn field(settings: serde_json::Value) -> FieldDefinition {
        FieldDefinition {
            settings,
            ..FieldDefinition::new("body", FieldType::TextLong).label("Body")
        }
    }

    fn formats(element: &FormElement) -> serde_json::Value {
        serde_json::from_str(element.attr("data-formats").unwrap().as_str().unwrap()).unwrap()
    }

    #[test]
    fn a_field_that_does_not_choose_the_editor_is_untouched() {
        for settings in [json!({}), json!({"editor": "plain"}), json!({"editor": 1})] {
            let element = attach(FormElement::textarea(10), &field(settings), |_| true);
            assert!(element.attr(ATTRIBUTE).is_none());
            assert!(element.attr("data-formats").is_none());
        }
    }

    #[test]
    fn the_editor_is_told_the_offered_formats_and_what_each_keeps() {
        let rich = field(json!({"editor": "rich_text"}));
        let element = attach(FormElement::textarea(10), &rich, |f| {
            f == "filtered_html" || f == "plain_text"
        });
        let formats = formats(&element);
        assert_eq!(formats.as_object().unwrap().len(), 2);
        assert_eq!(
            formats["plain_text"],
            json!({"filter": "escape", "newlines": true})
        );
        let html = &formats["filtered_html"];
        assert_eq!(html["filter"], "html");
        assert!(html["tags"].as_array().unwrap().contains(&json!("h2")));
        assert_eq!(html["attributes"]["a"], json!(["href", "title", "target"]));
        assert_eq!(html["attributes"]["*"], json!(["lang", "title"]));
        let none = attach(FormElement::textarea(10), &rich, |_| false);
        assert!(none.attr(ATTRIBUTE).is_none());
    }

    /// What the editor is told a format keeps on every tag is what it keeps.
    #[test]
    fn the_generic_attributes_are_the_ones_the_filter_keeps() {
        let html = r#"<p title="a" lang="it" id="b" class="c" dir="rtl">x</p>"#;
        let kept = super::super::filter::FilterPipeline::for_format("filtered_html").process(html);
        for name in ["title", "lang", "id", "class", "dir"] {
            assert_eq!(
                kept.contains(&format!(" {name}=")),
                super::super::filter::GENERIC_ATTRIBUTES.contains(&name),
                "{name}: {kept}"
            );
        }
    }
}
