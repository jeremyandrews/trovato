//! The types of a site whose long text field is limited to see (B660).
//!
//! `item_search_vector` leaves a field limited to see out of an item's search
//! vector, by the settings the item's own site's type has. A result also shows
//! a piece of the long text, which it reads from the item and not from the
//! vector: of an item of such a type it shows the title alone, to everyone, as
//! the vector is one for everyone.

use anyhow::{Context, Result};
use sqlx::PgPool;

/// SQL: whether the type row `alias` limits its long text field (`body` or
/// `field_body`) to see. Constant SQL around a name the kernel writes.
pub(crate) fn limited_text_sql(alias: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM jsonb_array_elements( \
             CASE WHEN jsonb_typeof({alias}.settings->'fields') = 'array' \
                  THEN {alias}.settings->'fields' ELSE '[]'::jsonb END) f \
         WHERE f->>'field_name' IN ('body', 'field_body') \
           AND f->'settings'->'access'->'view' = 'true'::jsonb)"
    )
}

/// The types of the request's site whose long text field (`body` or
/// `field_body`) is limited to see: none, and no statement, on the network host
/// and a single site.
///
/// # Errors
///
/// When they cannot be read: a search then fails rather than show the text.
pub(super) async fn limited_types(pool: &PgPool) -> Result<LimitedTypes> {
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        return Ok(LimitedTypes(Vec::new()));
    };
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT t.type FROM item_types_of($1) t WHERE {}",
        limited_text_sql("t")
    )))
    .bind(site)
    .fetch_all(pool)
    .await
    .map(LimitedTypes)
    .context("failed to read the site's limited types")
}

/// Types of whose items a result shows the title alone.
pub(super) struct LimitedTypes(Vec<String>);

impl LimitedTypes {
    /// `source`, the text a snippet is made of, or the title alone for these
    /// types.
    pub(super) fn snippet_source(&self, source: &str, title: &str) -> String {
        if self.0.is_empty() {
            return source.to_string();
        }
        let names: Vec<String> = self
            .0
            .iter()
            .map(|name| format!("'{}'", name.replace('\'', "''")))
            .collect();
        format!(
            "CASE WHEN item.type IN ({}) THEN {title} ELSE {source} END",
            names.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_of_a_limited_type_shows_its_title() {
        let none = LimitedTypes(Vec::new());
        assert_eq!(none.snippet_source("body", "title"), "body");
        let types = LimitedTypes(vec!["recipe".into(), "o'dd".into()]);
        assert_eq!(
            types.snippet_source("body", "title"),
            "CASE WHEN item.type IN ('recipe', 'o''dd') THEN title ELSE body END"
        );
    }
}
