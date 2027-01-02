//! Gather query engine module.
//!
//! This module provides:
//! - CategoryService: Manages categories, tags, and hierarchies
//! - GatherService: Executes declarative gather queries
//! - GatherQueryBuilder: SeaQuery-based SQL generation
//! - GatherExtensionRegistry: Plugin-provided filter/relationship/sort extensions
//! - Types: QueryDefinition, QueryDisplay, FilterOperator, etc.

mod access;
pub mod audience;
pub(crate) mod category_service;
pub mod extension;
mod facet;
pub mod field_index;
pub mod field_sql;
mod gather_service;
mod handlers;
pub(crate) mod item_links;
pub mod joinable;
#[doc(hidden)]
pub mod lean_spec;
pub mod page_size;
mod paging;
mod query_builder;
pub mod ranked;
mod registry;
pub mod store;
mod tag_cursor;
pub mod term_taps;
pub mod types;

#[allow(unused_imports)]
pub(crate) use access::governing_field;
pub use access::{GatherAccessConfig, GatherDenied, authorize_gather};
pub use audience::GatherAudiences;
#[allow(unused_imports)]
pub use category_service::CategoryService;
#[allow(unused_imports)]
pub use extension::{
    FilterContext, FilterExtension, FilterHandler, GatherExtensionDeclaration,
    GatherExtensionRegistry, RelationshipExtension, SortContext, SortExtension, SortHandler,
};
pub use facet::{FacetAccess, OptionValues};
#[allow(unused_imports)]
pub use gather_service::{
    AddressTaken, ExportPlan, ExportRefusal, ExportWindow, GatherConfig, GatherService,
    MAX_ITEMS_PER_PAGE, PluginScope, Standing, VocabularyViewCheck,
};
#[allow(unused_imports)]
pub use handlers::{HierarchicalInFilterHandler, JsonbArrayContainsFilterHandler};
pub use joinable::{
    JoinableTable, RowScope, is_joinable_table, joinable_table, register_joinable_table,
    unregister_joinable_table,
};
#[allow(unused_imports)]
pub use query_builder::{CategoryHierarchyQuery, GatherQueryBuilder};
#[allow(unused_imports)]
pub use types::{
    AggregateFunction, Aggregation, Conjunction, ContextualValue, DisplayFormat, DisplayLayout,
    ExposedSort, ExposedWidget, FilterGroup, FilterOperator, FilterValue, FirstRows, GatherAccess,
    GatherQuery, GatherResult, GatherRoute, GatherRouteParam, GroupOrder, GroupTransform,
    GroupingLevel, IncludeDefinition, JoinType, MAX_GROUP_DEPTH, MAX_GROUPING_LEVELS, NullsOrder,
    PagerConfig, PagerKind, PagerStyle, QueryAggregate, QueryContext, QueryDefinition,
    QueryDisplay, QueryField, QueryFilter, QueryRelationship, QuerySort, RelationshipMode,
    RowChoice, RowField, SortDirection, SpreadChoice, WrapperConfig,
};

/// `make`'s future, on the heap.
///
/// `Box::pin(work())` builds the future in the caller's frame first, and an
/// unoptimised build keeps that room for as long as the caller runs. Built
/// here, it costs the caller a pointer. A gather runs, and its page is drawn,
/// deep in the middleware's stack, so their large steps are made this way.
#[inline(never)]
pub(crate) fn boxed<F: std::future::Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

/// The time a statement of a site's gather may take; a search's may take as long.
pub(crate) const SITE_STATEMENT_TIMEOUT: &str = "10s";

/// The words a full text filter's `value` asks for, each on its own: letters and digits,
/// whatever stands between them.
fn full_text_words(value: &str) -> Vec<&str> {
    value
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect()
}

/// [`full_text_words`] as `to_tsquery` text that asks for all of them; `None` with none.
fn full_text_query(value: &str) -> Option<String> {
    let words = full_text_words(value);
    (!words.is_empty()).then(|| words.join(" & "))
}
