//! What a row of a `dense` list shows under its title (docs/design/themes.md,
//! "Cronaca: technical news"): a line of summary, then the author and
//! comment count of the meta line, whose date is the row's `log`. A
//! theme with the `most_discussed` signature (Cronaca) gets it as `brief`
//! on each dense row (`post_list::briefed`); no other theme pays for it.

use super::plan::ItemData;
use crate::content::FilterPipeline;

/// The longest summary a brief carries, in characters; the theme shows one
/// line of it.
const SUMMARY_LENGTH: usize = 200;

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
        let text_of = |field: Option<&trovato_sdk::types::FieldDefinition>| {
            let value = item.fields.get(&field?.field_name)?;
            let value = *crate::content::field_value::form_values(Some(value)).first()?;
            let (text, format) = super::plan::stored_text(value)?;
            let html = FilterPipeline::for_format(format).process(text);
            Some(crate::content::page_meta::plain_text(&html)).filter(|t| !t.is_empty())
        };
        let summary = text_of(super::lens::summary_field(&item.definitions))
            .or_else(|| text_of(super::lens::body_field(&item.definitions)));
        Self {
            summary: summary.map(|text| {
                super::format::trim_text(
                    &text,
                    SUMMARY_LENGTH,
                    super::format::Unit::Characters,
                    "…",
                )
                .0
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
    use trovato_sdk::types::{FieldDefinition, FieldType};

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
