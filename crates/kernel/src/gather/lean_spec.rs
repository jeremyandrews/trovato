//! Pure entry points for the Lean differential test (B400b).
//!
//! `verification/Trovato/GatherPaging.lean` and `FieldFilter.lean` model the
//! paging plan and the field filter of an access checked Gather. The
//! integration test `tests/gather_lean_differential_test.rs` runs the Lean
//! oracle and the Rust on the same cases; it cannot reach the crate private
//! planner or filter, so this module hands it thin wrappers. Nothing here is
//! used by the server, and none of it decides anything: each function only
//! calls the code the service calls.

use super::GatherQueryBuilder;
use super::access::{self, GatherAccessConfig};
use super::paging::{Candidate, PageRequest, plan_page};
use super::types::{QueryDefinition, QueryField, QuerySort, SortDirection};
use crate::models::stage::LIVE_STAGE_ID;
use std::collections::HashMap;
use uuid::Uuid;

/// One candidate row of a paging case: its item id, its place in the sort
/// order by key (ties allowed) and whether the viewer may see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecRow {
    /// The item id (unique in a case).
    pub id: u64,
    /// The sort key.
    pub key: i64,
    /// Whether the access decision lets the viewer see the row.
    pub visible: bool,
}

/// What the plan returns for one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecPage {
    /// The ids on the page, in order.
    pub ids: Vec<u64>,
    /// Whether the page is cut short by the scan cap.
    pub capped: bool,
    /// The total the pager shows.
    pub total: u64,
    /// Whether that total is only a lower bound.
    pub total_is_lower_bound: bool,
}

/// One term of an `ORDER BY`: the column and whether it is descending.
type OrderTerm = (String, bool);

/// The `ORDER BY` terms the query builder writes for an Item gather sorted
/// ascending on one column (`created`, standing for a case's sort key), read
/// from the SQL it builds. `add_sorts` decides whether the order ends on the
/// item id, and in which direction; this only reads what it wrote.
///
/// # Panics
///
/// When the built SQL has no `ORDER BY`, or a term is not `<column>
/// <direction>`: the builder's output changed shape and the adapter must
/// follow it.
fn item_gather_order() -> &'static [OrderTerm] {
    static ORDER: std::sync::OnceLock<Vec<OrderTerm>> = std::sync::OnceLock::new();
    ORDER.get_or_init(|| {
        let definition = QueryDefinition {
            base_table: "item".to_string(),
            sorts: vec![QuerySort {
                as_listed: false,
                field: "created".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
                table_alias: None,
            }],
            ..QueryDefinition::default()
        };
        let sql = GatherQueryBuilder::new(definition, LIVE_STAGE_ID).build_window(0, 1);
        let (_, order_by) = sql
            .rsplit_once(" ORDER BY ")
            .unwrap_or_else(|| panic!("no ORDER BY in {sql}"));
        let order_by = order_by.split(" LIMIT ").next().unwrap_or(order_by);
        order_by
            .split(", ")
            .map(|term| {
                let (column, direction) = term
                    .rsplit_once(' ')
                    .unwrap_or_else(|| panic!("an ORDER BY term without a direction: {sql}"));
                (column.to_string(), direction == "DESC")
            })
            .collect()
    })
}

/// Put `rows` in the order an Item gather's SQL returns them in, by the
/// `ORDER BY` the query builder writes: the sort key, then whatever terms
/// `add_sorts` appends (the item id, so that tied rows have one order). Rows
/// the terms leave tied keep the order they came in, as the database may
/// return them in any order.
///
/// # Panics
///
/// When the order does not start on the sort key, or names a column other
/// than the key and the item id.
pub fn rank_order(rows: &mut [SpecRow]) {
    let order = item_gather_order();
    assert_eq!(
        order.first(),
        Some(&("\"item\".\"created\"".to_string(), false)),
        "the order starts on the sort key"
    );
    rows.sort_by(|a, b| {
        order[1..]
            .iter()
            .fold(a.key.cmp(&b.key), |acc, (column, desc)| {
                assert_eq!(column, "\"item\".\"id\"", "an order term other than the id");
                let by_id = if *desc {
                    b.id.cmp(&a.id)
                } else {
                    a.id.cmp(&b.id)
                };
                acc.then(by_id)
            })
    });
}

/// Page `page` of `per_page` rows over `ordered` candidates, asked for by
/// number alone (no `page_at` anchor), as the planner plans it.
pub fn plan_bare_page(
    ordered: &[SpecRow],
    page: u32,
    per_page: u32,
    cfg: GatherAccessConfig,
) -> SpecPage {
    let candidates: Vec<Candidate> = ordered
        .iter()
        .map(|r| Candidate {
            id: Uuid::from_u128(u128::from(r.id)),
            visible: r.visible,
        })
        .collect();
    let planned = plan_page(&candidates, &PageRequest::page(page), per_page, cfg);
    SpecPage {
        ids: planned
            .ids
            .iter()
            .map(|id| u64::try_from(id.as_u128()).unwrap_or(u64::MAX))
            .collect(),
        capped: planned.outcome.capped,
        total: planned.outcome.total,
        total_is_lower_bound: planned.outcome.total_is_lower_bound,
    }
}

/// Filter one projected row as `fetch_access_filtered` does: the gather's
/// `fields` (none listed means `SELECT item.*`), the item field names
/// `apply_field_filtering` asks about, the decision `may` gives each, then
/// `filter_row_fields`. `has_type` false leaves the row undecided, which the
/// model covers and the service never does: every row it returns has its
/// item's type beside it.
pub fn filter_gather_row(
    row: &mut serde_json::Value,
    fields: &[QueryField],
    may: &dyn Fn(&str) -> bool,
    has_type: bool,
) {
    let is_star = fields.is_empty();
    let field_map = access::field_projection_map(fields);
    let whole_fields_keys = access::whole_fields_projection_keys(fields);
    let output_keys: Vec<String> = fields.iter().map(|f| f.result_key().to_string()).collect();
    let decisions: HashMap<String, bool> =
        access::field_names_to_decide(row, is_star, &field_map, &whole_fields_keys)
            .into_iter()
            .map(|name| {
                let allowed = may(&name);
                (name, allowed)
            })
            .collect();
    access::filter_row_fields(
        row,
        is_star,
        &field_map,
        &whole_fields_keys,
        &output_keys,
        has_type.then_some(&decisions),
    );
}

/// The item `access_item_from_row` rebuilds from a projected gather row.
pub fn rebuilt_item(row: &serde_json::Value) -> Option<crate::models::Item> {
    access::access_item_from_row(row)
}

/// The item fields a plugin whose manifest declares `access` is sent with an
/// access question about `item`, as `ItemService` builds its access input.
pub fn plugin_access_fields(
    access: &crate::plugin::AccessDecl,
    item: &crate::models::Item,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    crate::content::item_service::declared_input_fields(access, &item.item_type, &item.fields)
}
