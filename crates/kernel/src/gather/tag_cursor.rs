//! Tag pages by cursor (BG11 part 7, BL-166): a gather that lists the items
//! holding one tag, newest first, reads them from `item_tag_index` by keyset
//! instead of filtering `item` and counting the result.
//!
//! [`plan`] decides whether a definition is such a gather. Its page is then
//! read in batches of the index ([`crate::aggregate::tag_index::KEYSET_SQL`]
//! joined to the definition's own query for each entry, so every predicate
//! and the projection are the gather's), each row checked by `check_access`,
//! until the page and one more row are found, the index ends, or the access
//! pass's scan cap is reached. The page links "previous" and "next" by
//! [`Cursor`]; it shows no total, so it never says that rows the viewer
//! cannot see exist, and runs no `count(*)`.
//!
//! A `has_tag_or_descendants` filter keeps the counted path: its tag set is a
//! subtree, which one index range does not hold.

use uuid::Uuid;

use super::types::{FilterOperator, FilterValue, QueryDefinition, SortDirection};
use crate::models::stage::LIVE_STAGE_ID;

/// Which way a [`Cursor`] reads from its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    /// The entries after the position, newest first: a "next" link.
    After,
    /// The entries before the position, oldest first and shown reversed: a
    /// "previous" link.
    Before,
}

/// A position in a tag's index, `(created, item_id)`, and which way to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cursor {
    /// Which way to read.
    pub direction: Direction,
    /// The entry's `created`.
    pub created: i64,
    /// The entry's item id.
    pub item: Uuid,
}

impl Cursor {
    /// The first page's cursor: after every entry.
    pub(crate) fn first() -> Self {
        let (created, item) = crate::aggregate::tag_index::FIRST_CURSOR;
        Self {
            direction: Direction::After,
            created,
            item,
        }
    }

    /// The cursor as a `page_at` link parameter: `a.<created>.<id>` or
    /// `b.<created>.<id>`.
    pub(crate) fn to_token(self) -> String {
        let way = match self.direction {
            Direction::After => 'a',
            Direction::Before => 'b',
        };
        format!("{way}.{}.{}", self.created, self.item.simple())
    }

    /// The cursor a `page_at` parameter names, when it is one; anything else
    /// is the first page.
    pub(crate) fn from_token(token: &str) -> Option<Self> {
        let mut parts = token.split('.');
        let direction = match parts.next()? {
            "a" => Direction::After,
            "b" => Direction::Before,
            _ => return None,
        };
        let created: i64 = parts.next()?.parse().ok()?;
        let item = Uuid::parse_str(parts.next()?).ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            direction,
            created,
            item,
        })
    }
}

/// The tag a gather lists by cursor, when `definition` is a tag page read on
/// `stage_ids`: a gather over `item` of one type, joining nothing (a join
/// could give an item more than one row, and a cursor names an item), of
/// content only, on Live alone, newest first (`created` descending, and `id`
/// descending after it if at all), with exactly one `has_tag` filter naming
/// one tag, at the top level, on a top level field `is_tag_field` says the
/// index holds (an item holding the tag in any other field would be lost), a
/// top level `status` equals 1 filter (the index holds published items only,
/// so a gather that may list unpublished ones to those who can see them keeps
/// the counted path), and nothing that changes the rows' order or grouping
/// (no aggregation, no relevance order, not network wide).
pub(crate) fn plan(
    definition: &QueryDefinition,
    stage_ids: &[Uuid],
    is_tag_field: impl Fn(&str) -> bool,
) -> Option<Uuid> {
    if definition.base_table != "item"
        || definition.item_type.is_none()
        || !definition.relationships.is_empty()
        || stage_ids != [LIVE_STAGE_ID]
        || definition.aggregation.is_set()
        || definition.network_wide
        || definition
            .relevance_order
            .as_ref()
            .is_some_and(|ids| !ids.is_empty())
        || !definition
            .kinds
            .iter()
            .all(|k| k == crate::content::kind::CONTENT_KIND)
    {
        return None;
    }
    let newest_first = |field: &str, s: &super::types::QuerySort| {
        s.field == field
            && s.direction == SortDirection::Desc
            && s.table_alias.is_none()
            && s.nulls.is_none()
            && !s.as_listed
    };
    let sorted = match definition.sorts.as_slice() {
        [created] => newest_first("created", created),
        [created, id] => newest_first("created", created) && newest_first("id", id),
        _ => false,
    };
    if !sorted {
        return None;
    }
    let published = definition.filters.iter().any(|f| {
        f.field == "status"
            && f.table_alias.is_none()
            && f.operator == FilterOperator::Equals
            && match &f.value {
                FilterValue::Integer(1) => true,
                FilterValue::String(s) => s == "1",
                _ => false,
            }
    });
    if !published {
        return None;
    }
    let mut tags = definition
        .filters
        .iter()
        .filter(|f| f.operator == FilterOperator::HasTag);
    let filter = tags.next()?;
    if tags.next().is_some() || filter.table_alias.is_some() {
        return None;
    }
    let field = filter.field.strip_prefix("fields.")?;
    if field.contains('.') || !is_tag_field(field) {
        return None;
    }
    if definition
        .group_filters()
        .into_iter()
        .any(|f| f.operator == FilterOperator::HasTag)
    {
        return None;
    }
    filter.value.as_uuid()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn tag_page(tag: Uuid) -> QueryDefinition {
        serde_json::from_value(serde_json::json!({
            "base_table": "item",
            "item_type": "blog",
            "filters": [
                { "field": "status", "operator": "equals", "value": 1 },
                { "field": "fields.field_tags", "operator": "has_tag", "value": tag.to_string() }
            ],
            "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
        }))
        .expect("a definition")
    }

    #[test]
    fn a_tag_page_on_live_is_read_by_cursor() {
        let tag = Uuid::now_v7();
        assert_eq!(
            plan(&tag_page(tag), &[LIVE_STAGE_ID], tags_field),
            Some(tag)
        );
    }

    #[test]
    fn anything_else_keeps_the_counted_path() {
        let tag = Uuid::now_v7();
        assert_eq!(
            plan(&tag_page(tag), &[Uuid::now_v7()], tags_field),
            None,
            "a stage"
        );
        let mut oldest = tag_page(tag);
        oldest.sorts[0].direction = SortDirection::Asc;
        assert_eq!(
            plan(&oldest, &[LIVE_STAGE_ID], tags_field),
            None,
            "oldest first"
        );
        let mut subtree = tag_page(tag);
        subtree.filters[1].operator = FilterOperator::HasTagOrDescendants;
        assert_eq!(
            plan(&subtree, &[LIVE_STAGE_ID], tags_field),
            None,
            "a subtree"
        );
        let mut wide = tag_page(tag);
        wide.network_wide = true;
        assert_eq!(
            plan(&wide, &[LIVE_STAGE_ID], tags_field),
            None,
            "network wide"
        );
        let mut comments = tag_page(tag);
        comments.kinds = vec!["comment".to_string()];
        assert_eq!(
            plan(&comments, &[LIVE_STAGE_ID], tags_field),
            None,
            "another kind"
        );
        let mut unpublished_too = tag_page(tag);
        unpublished_too.filters.remove(0);
        assert_eq!(
            plan(&unpublished_too, &[LIVE_STAGE_ID], tags_field),
            None,
            "no status filter"
        );
        let mut joined = tag_page(tag);
        joined.relationships = vec![
            serde_json::from_value(serde_json::json!({
                "name": "translations",
                "target_table": "item_translation",
                "local_field": "id",
                "foreign_field": "item_id"
            }))
            .expect("a relationship"),
        ];
        assert_eq!(
            plan(&joined, &[LIVE_STAGE_ID], tags_field),
            None,
            "a join may give an item two rows"
        );
        let mut other_field = tag_page(tag);
        other_field.filters[1].field = "fields.field_related".to_string();
        assert_eq!(
            plan(&other_field, &[LIVE_STAGE_ID], tags_field),
            None,
            "a field the index does not hold"
        );
        let mut nested = tag_page(tag);
        nested.filters[1].field = "fields.field_tags.inner".to_string();
        assert_eq!(
            plan(&nested, &[LIVE_STAGE_ID], tags_field),
            None,
            "a path inside a field"
        );
        let mut untyped = tag_page(tag);
        untyped.item_type = None;
        assert_eq!(
            plan(&untyped, &[LIVE_STAGE_ID], tags_field),
            None,
            "no type, so no field definitions"
        );
    }

    /// The fields the index holds in these definitions.
    fn tags_field(name: &str) -> bool {
        name == "field_tags"
    }

    #[test]
    fn a_cursor_round_trips_and_nothing_else_parses() {
        let cursor = Cursor {
            direction: Direction::Before,
            created: 1_700_000_000,
            item: Uuid::now_v7(),
        };
        assert_eq!(Cursor::from_token(&cursor.to_token()), Some(cursor));
        let first = Cursor::first();
        assert_eq!(Cursor::from_token(&first.to_token()), Some(first));
        for token in [
            "",
            "a",
            "a.1",
            "c.1.00000000000000000000000000000000",
            "10.ab.0.cd",
        ] {
            assert_eq!(Cursor::from_token(token), None, "{token}");
        }
    }
}
