//! A site's own types whose long text field is limited to see (B660).
//!
//! `item_search_vector` leaves a field limited to see out of an item's search
//! vector, but it reads the limits of the network's types alone. Of an item of
//! a site's own type it indexes the title and the long text field, which it
//! knows by its two names (`body` and `field_body`) and not by the type. So on
//! a site's own host the searches here leave that field out themselves, for
//! everyone, as the vector does for a network type: such an item is found by
//! its title, and its text is not in the result.
//!
//! The title is the only part of such a vector with weight `A`.

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

/// The site's own types whose long text field is limited to see, as a query
/// for one column, `type`. `site` is the site's id as SQL.
fn limited_types_sql(site: &str) -> String {
    format!(
        "SELECT s.type FROM site_item_type s WHERE s.tenant_id = {site} \
         AND EXISTS (SELECT 1 FROM jsonb_array_elements( \
             CASE WHEN jsonb_typeof(s.settings->'fields') = 'array' \
                  THEN s.settings->'fields' ELSE '[]'::jsonb END) f \
         WHERE f->>'field_name' IN ('body', 'field_body') \
           AND f->'settings'->'access'->'view' = 'true'::jsonb)"
    )
}

/// The types of the request's site that [`limited_types_sql`] names: none, and
/// no statement, on the network host and a single site.
///
/// # Errors
///
/// When they cannot be read: a search then fails rather than show the text.
pub(super) async fn limited_types(pool: &PgPool) -> Result<LimitedTypes> {
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        return Ok(LimitedTypes(Vec::new()));
    };
    sqlx::query_scalar(sqlx::AssertSqlSafe(limited_types_sql("$1")))
        .bind(site)
        .fetch_all(pool)
        .await
        .map(LimitedTypes)
        .context("failed to read the site's limited types")
}

/// Types whose items are searched by their title alone.
pub(super) struct LimitedTypes(Vec<String>);

impl LimitedTypes {
    /// The condition that a row of `item` is of one of these types.
    fn holds(&self) -> String {
        let names: Vec<String> = self
            .0
            .iter()
            .map(|name| format!("'{}'", name.replace('\'', "''")))
            .collect();
        format!("item.type IN ({})", names.join(", "))
    }

    /// `sql`, in which `search_vector` is the vector of a row of `item`, with
    /// the vector these types are searched by. The vector is replaced rather
    /// than a condition added, so a word left out (`-word`) does not tell
    /// whether the limited text holds it. Unchanged when there is no such type.
    pub(super) fn vector_in(&self, sql: &str) -> String {
        if self.0.is_empty() {
            return sql.to_string();
        }
        let vector = format!(
            "(CASE WHEN {} THEN ts_filter(search_vector, '{{a}}') ELSE search_vector END)",
            self.holds()
        );
        sql.replace("search_vector", &vector)
    }

    /// `source`, the text a snippet is made of, or the title alone for these
    /// types.
    pub(super) fn snippet_source(&self, source: &str, title: &str) -> String {
        if self.0.is_empty() {
            return source.to_string();
        }
        format!("CASE WHEN {} THEN {title} ELSE {source} END", self.holds())
    }
}

/// For a listing's full text filter over the `item` table `table`, on a site's
/// own host: the condition to add to a match of `query` (SQL) that holds every
/// word it names, `None` elsewhere. Such a query has no word left out, so an
/// added condition says all that [`LimitedTypes::vector_in`] does, and the
/// match keeps its index.
pub(crate) fn listing_condition(table: &str, query: &str) -> Option<String> {
    let site: Uuid = crate::tenant_scope::site_host_tenant()?;
    Some(format!(
        "({table}.type NOT IN ({}) OR ts_filter({table}.search_vector, '{{a}}') @@ {query})",
        limited_types_sql(&format!("'{site}'::uuid"))
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_without_limited_types_searches_as_ever() {
        let none = LimitedTypes(Vec::new());
        assert_eq!(none.vector_in("search_vector @@ q"), "search_vector @@ q");
        assert_eq!(none.snippet_source("body", "title"), "body");
    }

    #[test]
    fn a_limited_type_is_searched_by_its_title() {
        let types = LimitedTypes(vec!["recipe".into(), "o'dd".into()]);
        assert_eq!(
            types.vector_in("search_vector @@ q"),
            "(CASE WHEN item.type IN ('recipe', 'o''dd') \
             THEN ts_filter(search_vector, '{a}') ELSE search_vector END) @@ q"
        );
        assert_eq!(
            types.snippet_source("body", "title"),
            "CASE WHEN item.type IN ('recipe', 'o''dd') THEN title ELSE body END"
        );
    }

    #[test]
    fn a_listing_off_a_sites_host_gets_no_condition() {
        assert!(listing_condition("item", "q").is_none());
    }
}
