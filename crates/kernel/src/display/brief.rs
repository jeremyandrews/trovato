//! What a row of a `dense` list shows under its title (docs/design/themes.md,
//! "Cronaca: technical news"): a line of summary, then the author, category
//! and comment count of the meta line, whose date is the row's `log`. A
//! theme with the `most_discussed` signature (Cronaca) gets it as `brief`
//! on each dense row (`post_list::briefed`); no other theme pays for it.

use serde_json::Value;

use super::plan::ItemData;
use crate::content::FilterPipeline;

/// The longest summary a brief carries, in characters; the theme shows one
/// line of it.
const SUMMARY_LENGTH: usize = 200;

/// A dense row's brief, each part `None` when the post has none.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Brief {
    /// The summary field's text, else the body's, as plain text, cut.
    pub summary: Option<String>,
    /// The author's name as the byline shows it.
    pub author: Option<String>,
    /// The first category's label.
    pub category: Option<String>,
    /// The stored comment count, when the list loaded it.
    pub comments: Option<i64>,
}

impl Brief {
    /// The brief of `item`, whose first category is `category`.
    pub fn of(item: &ItemData, category: Option<&str>, comments: Option<i64>) -> Self {
        let text_of = |field: Option<&trovato_sdk::types::FieldDefinition>| {
            let value = item.fields.get(&field?.field_name)?;
            let value = *crate::content::field_value::form_values(Some(value)).first()?;
            let html = match value {
                Value::String(text) => FilterPipeline::plain_text().process(text),
                _ => FilterPipeline::for_format(value.get("format")?.as_str()?)
                    .process(value.get("value")?.as_str()?),
            };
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
            category: category.map(str::to_string),
            comments,
        }
    }
}
