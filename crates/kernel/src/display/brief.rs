//! What a row of a `dense` list shows under its title (docs/design/themes.md,
//! "Cronaca: technical news"): a line of summary, then the author and
//! comment count of the meta line, whose date is the row's `log`. A
//! theme with the `most_discussed` signature (Cronaca) gets it as `brief`
//! on each dense row (`post_list::briefed`); no other theme pays for it.

use serde_json::Value;
use trovato_sdk::types::FieldDefinition;

use super::plan::ItemData;
use crate::content::FilterPipeline;
use crate::content::page_meta::plain_text;

/// The longest summary a brief carries, in characters; the theme shows one
/// line of it.
const SUMMARY_LENGTH: usize = 200;

/// What `text` reads of the summary field, else of the body; `None` when it
/// reads neither.
pub fn summary(
    definitions: &[FieldDefinition],
    text: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    [
        super::lens::summary_field(definitions),
        super::lens::body_field(definitions),
    ]
    .into_iter()
    .flatten()
    .find_map(|field| text(&field.field_name))
}

/// The text `part` takes from the HTML of a stored text's first `most` bytes,
/// cut to `SUMMARY_LENGTH`; `None` for an empty one and for a value of
/// another kind.
pub fn field_text(value: &Value, most: usize, part: fn(&str) -> String) -> Option<String> {
    let value = *crate::content::field_value::form_values(Some(value)).first()?;
    let (text, format) = super::plan::stored_text(value)?;
    let text = &text[..text.floor_char_boundary(most)];
    let text = part(&FilterPipeline::for_format(format).process(text));
    (!text.is_empty()).then(|| {
        super::format::trim_text(&text, SUMMARY_LENGTH, super::format::Unit::Characters, "…").0
    })
}

/// A dense row's brief, each part `None` when the post has none. It has no
/// category: its label would cost the page a term query.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Brief {
    /// The summary field's text, else the body's, as plain text, cut.
    pub summary: Option<String>,
    /// The author's name as the byline shows it.
    pub author: Option<String>,
    /// The stored comment count, when the list loaded it.
    pub comments: Option<i64>,
}

impl Brief {
    /// The brief of `item`, which has `comments` comments.
    pub fn of(item: &ItemData, comments: Option<i64>) -> Self {
        Self {
            summary: summary(&item.definitions, |name| {
                field_text(item.fields.get(name)?, usize::MAX, plain_text)
            }),
            author: item.meta.author.as_ref().map(|a| a.name.clone()),
            comments,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use trovato_sdk::types::FieldType;

    /// The summary is read as the planner reads stored text: an object with
    /// no format is plain text, a bare string too, and the body stands in
    /// only when there is no summary.
    #[test]
    fn the_summary_reads_every_stored_text_shape() {
        let item = |fields| ItemData {
            id: None,
            item_type: "post".into(),
            title: "Post".into(),
            fields,
            definitions: vec![
                FieldDefinition::new("field_summary", FieldType::TextLong),
                FieldDefinition::new("field_body", FieldType::TextLong),
            ],
            meta: Default::default(),
        };
        let body = json!({ "value": "<p>The body.</p>", "format": "filtered_html" });
        for (fields, want) in [
            (
                json!({ "field_summary": { "value": "Value only" }, "field_body": body }),
                "Value only",
            ),
            (
                json!({ "field_summary": "A bare string", "field_body": body }),
                "A bare string",
            ),
            (
                json!({ "field_summary": { "value": "<b>Formatted</b>", "format": "filtered_html" } }),
                "Formatted",
            ),
            (json!({ "field_body": body }), "The body."),
        ] {
            assert_eq!(
                Brief::of(&item(fields.clone()), None).summary.as_deref(),
                Some(want),
                "{fields}"
            );
        }
    }
}
