//! Gather query engine types.
//!
//! Provides type definitions for the declarative query builder:
//! - QueryDefinition: Query specification (filters, sorts, fields)
//! - QueryDisplay: Rendering configuration (format, pager)
//! - FilterOperator: Comparison operators including category-aware filters

use crate::tap::UserContext;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

/// Complete query definition for Gather queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDefinition {
    /// Base table to query (typically "item").
    #[serde(default = "default_base_table")]
    pub base_table: String,

    /// When set, this gather targets a lightweight-record type (P11g / D-54)
    /// rather than the Item table.
    ///
    /// `GatherService` resolves the name against the `RecordTypeRegistry` before
    /// the definition reaches the query builder: it sets [`Self::base_table`] to
    /// the record's table, clears [`Self::item_type`] and [`Self::stage_aware`],
    /// and rewrites every filter/sort/field logical name through the record's
    /// field map. `None` for every Item gather, so the Item build path — and its
    /// emitted SQL — is byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_type: Option<String>,

    /// Filter by content type (optional).
    pub item_type: Option<String>,

    /// Fields to select.
    #[serde(default)]
    pub fields: Vec<QueryField>,

    /// Filter conditions.
    #[serde(default)]
    pub filters: Vec<QueryFilter>,

    /// Boolean groups of filters, each ANDed with [`Self::filters`].
    ///
    /// A group joins its filters and its own groups with `and` or `or`, nested
    /// at most [`MAX_GROUP_DEPTH`] deep. Empty for every definition written
    /// before groups existed, and then the emitted SQL is unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filter_groups: Vec<FilterGroup>,

    /// `group_by`, `aggregates`, `having` and `distinct`: a summary of the base
    /// rows rather than the rows. Refused on content (see [`Aggregation`]).
    #[serde(flatten)]
    pub aggregation: Aggregation,

    /// Sort order.
    #[serde(default)]
    pub sorts: Vec<QuerySort>,

    /// Join relationships.
    #[serde(default)]
    pub relationships: Vec<QueryRelationship>,

    /// Named sub-queries to nest into parent results.
    #[serde(default)]
    pub includes: HashMap<String, IncludeDefinition>,

    /// Whether this query's base table has a `stage_id` column.
    /// Defaults to `true` (item table). Set to `false` for tables like
    /// `users`, `role`, `url_alias` that lack a `stage_id` column.
    #[serde(default = "default_true")]
    pub stage_aware: bool,

    /// Relevance-ranked id order for semantic-similarity results.
    ///
    /// Set by `GatherService::resolve_semantic_filters` when a
    /// `SemanticSimilarity` filter produces a ranked candidate set: the ids in
    /// descending similarity (closest first). When this is present **and the
    /// gather defines no explicit `sorts`**, the query builder emits
    /// `ORDER BY array_position(...)` so results come back most-similar-first.
    /// An explicit gather sort always takes precedence (a user sorting a
    /// semantic search by date gets date order).
    ///
    /// This is a transient resolution artifact, not part of a persisted query
    /// definition — it is `None` everywhere except inside the gather pipeline,
    /// so it is skipped during serialization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relevance_order: Option<Vec<Uuid>>,

    /// Who may run this gather at all.
    ///
    /// A gate in front of the query, not a row filter: when it names a
    /// permission, every path that serves a registered gather (its page, its
    /// route aliases, its feed and the JSON API) refuses a viewer without it
    /// before the query runs, and a menu link to the gather is not drawn for
    /// them. Item-level access still filters the rows of a gather the viewer
    /// may run. See [`GatherAccess`].
    ///
    /// Read from the top-level definition of a registered gather only; an
    /// include's `access` is not consulted, because an include runs as part of
    /// its parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<GatherAccess>,

    /// A gather over a per site table that deliberately lists every site's
    /// rows, the network front page say (hosted tenancy part 2). In `host`
    /// resolution mode every other gather is filtered to the request's site,
    /// and one flagged here is served on the configured network host only,
    /// never on a site's own host, where it does not exist. Absent, the
    /// default, is filtered: a definition nobody thought about fails closed.
    /// No effect in the `default` mode. Read from the top-level definition: a
    /// registered gather flagged here is hidden on a site host, and any
    /// definition run with it (one a plugin builds in code, say) is refused
    /// there.
    ///
    /// Its rows are of many sites, and what may be shown of a field is decided
    /// by the types of the request's site, the main one. For comments that is
    /// not enough, since each site has comment types of its own: of a comment it
    /// lists or joins, no field that a comment type adds is shown, filtered,
    /// ordered or joined by, on any site, for anyone but an administrator of the
    /// network. The options a filter offers are the main site's own values.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network_wide: bool,

    /// The kinds of item this gather lists: names from
    /// the `item_kind` registry (`content`, `comment`, `tag`, `form`,
    /// `profile`). Empty, the default and what a stored gather without the key
    /// reads as, means `["content"]`. Applies to a gather over `item` only; one
    /// over another base table ignores it. A kind other than content shows
    /// rows the item access check decides per kind (a later part), so none
    /// ships yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
}

/// Access rule declared on a gather definition (`definition.access`).
///
/// Declared in the definition JSON a plugin migration or a config file writes:
///
/// ```json
/// "access": { "permission": "view network devices" }
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GatherAccess {
    /// Permission a viewer must hold to run the gather. Administrators hold
    /// every permission. Empty or absent means the gather declares none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
}

/// How deep [`FilterGroup`]s may nest: a group inside a group inside a group.
pub const MAX_GROUP_DEPTH: usize = 3;

/// How a [`FilterGroup`] joins its members.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Conjunction {
    /// Every member holds.
    #[default]
    And,
    /// At least one member holds.
    Or,
}

/// A parenthesised set of filters, ANDed with the definition's other filters.
///
/// ```json
/// {"conjunction": "or", "filters": [...], "groups": [...]}
/// ```
///
/// A member that places no constraint (an empty `in` list, an absent URL
/// argument) is true, as it is at the top level: it drops out of an `and`
/// group, and makes an `or` group true. An empty group is true.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterGroup {
    /// `and` (the default) or `or`.
    #[serde(default)]
    pub conjunction: Conjunction,
    /// The group's filters.
    #[serde(default)]
    pub filters: Vec<QueryFilter>,
    /// Groups nested in this one.
    #[serde(default)]
    pub groups: Vec<FilterGroup>,
}

/// An aggregate function.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AggregateFunction {
    /// `COUNT(field)`, or `COUNT(*)` with no field.
    Count,
    /// `SUM(field)`.
    Sum,
    /// `MIN(field)`.
    Min,
    /// `MAX(field)`.
    Max,
    /// `AVG(field)`.
    Avg,
}

/// One aggregate column: `function(field) AS label`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryAggregate {
    /// The function.
    pub function: AggregateFunction,
    /// A base-table column; absent only for `count`, meaning `COUNT(*)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The key the value takes in a result row; a sort or `having` names it.
    pub label: String,
}

/// A definition's summary clauses.
///
/// Set any of them and the result rows are groups, not base rows: each row
/// holds the `group_by` columns and one key per aggregate label. `having`
/// filters name an aggregate label and compare it with a number; sorts name a
/// `group_by` column or a label. `distinct` alone returns the distinct
/// projected rows.
///
/// Refused on `item` and on record types: their rows are decided one at a
/// time after the query (`tap_item_access`, the role tier, field visibility),
/// and an aggregate would count or sum rows and fields the viewer may not see.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Aggregation {
    /// Base-table columns to group by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_by: Vec<String>,
    /// The aggregate columns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aggregates: Vec<QueryAggregate>,
    /// Conditions on aggregate labels, ANDed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub having: Vec<QueryFilter>,
    /// `SELECT DISTINCT`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub distinct: bool,
}

impl Aggregation {
    /// Whether any summary clause is set.
    pub fn is_set(&self) -> bool {
        self.distinct
            || !self.group_by.is_empty()
            || !self.aggregates.is_empty()
            || !self.having.is_empty()
    }

    /// Whether the rows are groups (any clause but `distinct` alone).
    pub fn is_grouped(&self) -> bool {
        !self.group_by.is_empty() || !self.aggregates.is_empty() || !self.having.is_empty()
    }

    /// The aggregate a label names.
    pub fn aggregate(&self, label: &str) -> Option<&QueryAggregate> {
        self.aggregates.iter().find(|a| a.label == label)
    }
}

impl FilterGroup {
    /// How deep this group nests: 1 for a group with no groups in it.
    pub fn depth(&self) -> usize {
        1 + self.groups.iter().map(Self::depth).max().unwrap_or(0)
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a QueryFilter>) {
        out.extend(&self.filters);
        for group in &self.groups {
            group.collect(out);
        }
    }

    fn collect_mut<'a>(&'a mut self, out: &mut Vec<&'a mut QueryFilter>) {
        out.extend(self.filters.iter_mut());
        for group in &mut self.groups {
            group.collect_mut(out);
        }
    }

    /// Keep only the filters `keep` accepts, at every depth. A group left empty
    /// constrains nothing.
    pub(crate) fn retain(&mut self, keep: &impl Fn(&QueryFilter) -> bool) {
        self.filters.retain(keep);
        for group in &mut self.groups {
            group.retain(keep);
        }
    }
}

impl FilterOperator {
    /// Whether the operator compares one column with a value, so it can read
    /// any table (not the tag, search and plugin operators, which read the
    /// base table).
    pub fn is_column_comparison(&self) -> bool {
        matches!(
            self,
            FilterOperator::Equals
                | FilterOperator::NotEquals
                | FilterOperator::Contains
                | FilterOperator::StartsWith
                | FilterOperator::EndsWith
                | FilterOperator::GreaterThan
                | FilterOperator::LessThan
                | FilterOperator::GreaterOrEqual
                | FilterOperator::LessOrEqual
                | FilterOperator::In
                | FilterOperator::NotIn
                | FilterOperator::IsNull
                | FilterOperator::IsNotNull
        )
    }
}

impl QueryDefinition {
    /// The filters inside [`Self::filter_groups`], at every depth.
    pub fn group_filters(&self) -> Vec<&QueryFilter> {
        let mut out = Vec::new();
        for group in &self.filter_groups {
            group.collect(&mut out);
        }
        out
    }

    /// The filters inside [`Self::filter_groups`], at every depth, to rewrite
    /// in place: a resolution pass that runs on `filters` runs on these too.
    pub fn group_filters_mut(&mut self) -> Vec<&mut QueryFilter> {
        let mut out = Vec::new();
        for group in &mut self.filter_groups {
            group.collect_mut(&mut out);
        }
        out
    }

    /// Every filter, top level and grouped.
    pub fn all_filters(&self) -> Vec<&QueryFilter> {
        let mut out: Vec<&QueryFilter> = self.filters.iter().collect();
        out.extend(self.group_filters());
        out
    }

    /// Whether any filter (top level or grouped) or relationship condition
    /// names the item the page shows ([`ContextualValue::CurrentItem`] or
    /// [`ContextualValue::CurrentItemField`], B186).
    pub fn names_current_item(&self) -> bool {
        let names_item = |filter: &QueryFilter| {
            matches!(
                filter.value,
                FilterValue::Contextual(
                    ContextualValue::CurrentItem | ContextualValue::CurrentItemField(_)
                )
            )
        };
        self.all_filters().into_iter().any(names_item)
            || self
                .relationships
                .iter()
                .any(|r| r.conditions.iter().any(names_item))
    }

    /// The arguments this gather declares: every name a filter (top level
    /// or grouped) or a relationship's condition reads as
    /// [`ContextualValue::UrlArg`], the places a read resolves them. What a
    /// page builder gather reference may give it (B540).
    pub fn declared_arguments(&self) -> std::collections::BTreeSet<String> {
        self.all_filters()
            .into_iter()
            .chain(self.relationships.iter().flat_map(|r| r.conditions.iter()))
            .filter_map(|filter| match &filter.value {
                FilterValue::Contextual(ContextualValue::UrlArg(name)) => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// The ids an "as listed" sort orders by: the values of the first top
    /// level `id` "in" filter on the base table, in their order, once each.
    /// `None` when the gather has no such filter; read after contextual
    /// values are resolved, so a contextual list gives its resolved ids.
    pub fn listed_ids(&self) -> Option<Vec<Uuid>> {
        let filter = self.filters.iter().find(|f| {
            f.field == "id" && f.operator == FilterOperator::In && f.table_alias.is_none()
        })?;
        let mut seen = std::collections::HashSet::new();
        Some(
            filter
                .value
                .as_uuid_list()
                .into_iter()
                .filter(|id| seen.insert(*id))
                .collect(),
        )
    }

    /// Whether the gather has the `id` "in" filter an "as listed" sort reads
    /// ([`Self::listed_ids`]), its values fixed or contextual.
    pub fn has_listed_ids(&self) -> bool {
        self.filters
            .iter()
            .any(|f| f.field == "id" && f.operator == FilterOperator::In && f.table_alias.is_none())
    }

    /// Every filter, top level and grouped, to rewrite in place.
    pub fn all_filters_mut(&mut self) -> Vec<&mut QueryFilter> {
        let mut out: Vec<&mut QueryFilter> = self.filters.iter_mut().collect();
        for group in &mut self.filter_groups {
            group.collect_mut(&mut out);
        }
        out
    }

    /// [`Self::all_filters_mut`] plus every relationship's `conditions`: the
    /// filters whose contextual values (`current_user`, `url_arg`, ...) a
    /// read resolves.
    pub fn filters_and_conditions_mut(&mut self) -> Vec<&mut QueryFilter> {
        let mut out: Vec<&mut QueryFilter> = self.filters.iter_mut().collect();
        for group in &mut self.filter_groups {
            group.collect_mut(&mut out);
        }
        for rel in &mut self.relationships {
            out.extend(rel.conditions.iter_mut());
        }
        out
    }

    /// How deep the filter groups nest; 0 with none.
    pub fn group_depth(&self) -> usize {
        self.filter_groups
            .iter()
            .map(FilterGroup::depth)
            .max()
            .unwrap_or(0)
    }
}

fn default_base_table() -> String {
    "item".to_string()
}

impl Default for QueryDefinition {
    fn default() -> Self {
        Self {
            base_table: default_base_table(),
            record_type: None,
            item_type: None,
            fields: Vec::new(),
            filters: Vec::new(),
            filter_groups: Vec::new(),
            aggregation: Aggregation::default(),
            sorts: Vec::new(),
            relationships: Vec::new(),
            includes: HashMap::new(),
            stage_aware: true,
            relevance_order: None,
            access: None,
            network_wide: false,
            kinds: Vec::new(),
        }
    }
}

/// Field to select in the query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryField {
    /// Field name (can use dots for JSONB paths: "fields.body").
    pub field_name: String,

    /// Optional table alias for joins.
    pub table_alias: Option<String>,

    /// Display label.
    pub label: Option<String>,
}

impl QueryField {
    /// The key this field takes in a result row.
    ///
    /// Rows come back as `row_to_json`, so a row's keys are the SQL column
    /// aliases. A `fields.`-prefixed field is projected as a JSONB extraction
    /// aliased to its label when it has one and to the path otherwise, while a
    /// plain column keeps its own name. A template that wants to read a value
    /// out of a row has to use the same rule, which is why it lives here rather
    /// than being spelled out again at each call site.
    pub fn result_key(&self) -> &str {
        match self.field_name.strip_prefix("fields.") {
            Some(path) => self.label.as_deref().unwrap_or(path),
            None => &self.field_name,
        }
    }

    /// The heading this field is displayed under: its label, or its field name
    /// when it has none.
    pub fn display_label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.field_name)
    }
}

/// Widget type used to render an exposed filter.
///
/// Each variant controls which HTML control is rendered for the filter in the
/// exposed-filter form. Missing `"widget"` keys in JSON deserialize to the
/// default `Text` variant so all existing query definitions are unaffected.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExposedWidget {
    /// Plain `<input type="text">` (default).
    #[default]
    Text,
    /// `<select>` with Any / Yes / No options for boolean fields.
    Boolean,
    /// `<select>` populated from a category's tag tree, indented by depth.
    #[serde(alias = "taxonomy_select")]
    CategorySelect {
        /// Category machine name to load tags from.
        #[serde(alias = "vocabulary")]
        category: String,
    },
    /// Dropdown when distinct values ≤ threshold, `<datalist>` autocomplete above.
    DynamicOptions {
        /// Field path used to query distinct values (e.g. `"fields.field_country"`).
        source_field: String,
        /// Threshold for switching from `<select>` to autocomplete `<datalist>`.
        #[serde(default = "default_autocomplete_threshold")]
        autocomplete_threshold: usize,
    },
}

fn default_autocomplete_threshold() -> usize {
    30
}

impl ExposedWidget {
    /// Returns `true` when this is the default `Text` widget (used for
    /// `skip_serializing_if` so unchanged queries stay compact).
    pub fn is_text(&self) -> bool {
        matches!(self, ExposedWidget::Text)
    }
}

/// Filter condition for queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryFilter {
    /// Field to filter on.
    pub field: String,

    /// Comparison operator.
    pub operator: FilterOperator,

    /// Value to compare against. Absent for `exists` and `not_exists`.
    #[serde(default = "null_filter_value")]
    pub value: FilterValue,

    /// The joined relationship (`join` mode) this filter reads, when not the
    /// base table. Same name and meaning as `QueryField.table_alias`. Inside a
    /// relationship's `conditions` it defaults to that relationship.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_alias: Option<String>,

    /// Whether user can modify this filter.
    #[serde(default)]
    pub exposed: bool,

    /// Label for exposed filter UI.
    pub exposed_label: Option<String>,

    /// Widget type for rendering this exposed filter.
    ///
    /// Defaults to `Text` when the key is absent so all existing query
    /// definitions deserialize without modification.
    #[serde(default, skip_serializing_if = "ExposedWidget::is_text")]
    pub widget: ExposedWidget,
}

fn null_filter_value() -> FilterValue {
    FilterValue::Null(())
}

/// Comparison operators for filtering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FilterOperator {
    /// Exact match.
    Equals,
    /// Not equal.
    NotEquals,
    /// Substring match (ILIKE %value%).
    Contains,
    /// Prefix match (ILIKE value%).
    StartsWith,
    /// Suffix match (ILIKE %value).
    EndsWith,
    /// Greater than.
    GreaterThan,
    /// Less than.
    LessThan,
    /// Greater than or equal.
    GreaterOrEqual,
    /// Less than or equal.
    LessOrEqual,
    /// Value in list.
    In,
    /// Value not in list.
    NotIn,
    /// Field is NULL.
    IsNull,
    /// Field is not NULL.
    IsNotNull,
    /// Has exact category tag.
    #[serde(rename = "has_tag")]
    HasTag,
    /// Has any of the specified tags.
    #[serde(rename = "has_any_tag")]
    HasAnyTag,
    /// Has all of the specified tags.
    #[serde(rename = "has_all_tags")]
    HasAllTags,
    /// Has tag or any of its descendants (hierarchical filter).
    #[serde(rename = "has_tag_or_descendants")]
    HasTagOrDescendants,
    /// PostgreSQL full-text search using tsvector/tsquery.
    #[serde(rename = "full_text_search")]
    FullTextSearch,
    /// Semantic similarity search via vector embeddings (pgvector).
    ///
    /// The filter value is a text query that gets embedded by the AI
    /// provider, then compared against stored item embeddings using
    /// cosine distance. Requires pgvector extension.
    #[serde(rename = "semantic_similarity")]
    SemanticSimilarity,
    /// A filter whose ranked candidate list comes from the named provider (a
    /// plugin, or the kernel's `trovato_semantic`). The filter value is the
    /// provider's input. A provider that is not registered fails the gather
    /// rather than listing unfiltered rows.
    #[serde(rename = "ranked")]
    Ranked(String),
    /// A relationship in `exists` mode has a matching row. The filter's
    /// `field` names the relationship; it needs no value.
    Exists,
    /// A relationship in `exists` mode has no matching row.
    NotExists,
    /// Custom filter provided by a plugin extension.
    #[serde(rename = "custom")]
    Custom(String),
}

/// Filter value types.
///
/// Variant order matters for `#[serde(untagged)]` — serde tries each in declaration
/// order. `Null` must be first (matches JSON `null`). `Contextual` must come before
/// `String` so that known contextual names like `"current_user"` are not consumed
/// as plain strings. `String` is the catch-all last.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FilterValue {
    /// Null/empty value (for IsNull/IsNotNull operators, or unset exposed filters).
    Null(()),
    /// Integer value.
    Integer(i64),
    /// Float value.
    Float(f64),
    /// Boolean value.
    Boolean(bool),
    /// UUID value.
    ///
    /// Only the canonical lowercase hyphenated spelling (`Uuid`'s own
    /// `Display`) deserializes here. `uuid::Uuid`'s `Deserialize` impl
    /// otherwise also accepts the simple (no hyphens), braced, URN and
    /// uppercase spellings, which would make this variant swallow a value a
    /// writer meant as plain text. Anything not already in that one spelling
    /// falls through to [`FilterValue::String`] unchanged — a filter value
    /// spelled that way compares as the exact text it was written as, which
    /// is what a JSONB text column storing that same spelling needs to match
    /// against.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    Uuid(Uuid),
    /// List of values (for In/NotIn operators).
    List(Vec<FilterValue>),
    /// Contextual value resolved at query time.
    ///
    /// Besides the derived spellings (`"current_user"`, `{"url_arg": "cat"}`,
    /// `{"current_item_field": "tags"}`), a string `"current_item.fields.<name>"`
    /// reads as [`ContextualValue::CurrentItemField`] (B186).
    #[serde(deserialize_with = "deserialize_contextual")]
    Contextual(ContextualValue),
    /// String value (catch-all for remaining string values).
    String(String),
}

/// Accepts only a string holding the canonical lowercase hyphenated spelling
/// of a UUID. Any other spelling (unhyphenated, braced, URN, uppercase) is a
/// deserialization error here, which — inside the `FilterValue` untagged
/// enum — makes serde fall through to [`FilterValue::String`] instead.
fn deserialize_canonical_uuid<'de, D>(deserializer: D) -> Result<Uuid, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    let parsed = Uuid::parse_str(&s).map_err(serde::de::Error::custom)?;
    if parsed.to_string() == s {
        Ok(parsed)
    } else {
        Err(serde::de::Error::custom("not the canonical UUID spelling"))
    }
}

/// The spelling of [`ContextualValue::CurrentItemField`] a site writes as a
/// plain string: `"current_item.fields.tags"` (B186).
const CURRENT_ITEM_FIELD_PREFIX: &str = "current_item.fields.";

/// A [`ContextualValue`] in its derived spelling, or a string
/// `"current_item.fields.<name>"` read as
/// [`ContextualValue::CurrentItemField`]. Anything else is an error here,
/// which inside the `FilterValue` untagged enum falls through to
/// [`FilterValue::String`], as before.
fn deserialize_contextual<'de, D>(deserializer: D) -> Result<ContextualValue, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if let Some(name) = value
        .as_str()
        .and_then(|s| s.strip_prefix(CURRENT_ITEM_FIELD_PREFIX))
        && !name.is_empty()
    {
        return Ok(ContextualValue::CurrentItemField(name.to_string()));
    }
    ContextualValue::deserialize(value).map_err(serde::de::Error::custom)
}

impl FilterValue {
    /// Returns `true` if this is a `Null` variant.
    pub fn is_null(&self) -> bool {
        matches!(self, FilterValue::Null(()))
    }

    /// Returns `true` when this value carries no constraint — the "the reader
    /// did not answer" state of an exposed filter.
    ///
    /// `Null`, an all-whitespace string and an empty list are unset. A
    /// `Contextual` value is **not**: it has not been resolved yet, and after
    /// resolution it may legitimately be the nil uuid (an anonymous
    /// `CurrentUser`), which must keep constraining or a reader-scoped gather
    /// would leak every row. Numbers, booleans and uuids are always set.
    ///
    /// Used by [`crate::gather::GatherService`] to drop unanswered exposed
    /// filters (**G-EXPOSED-FILTER-NO-MATCH-ALL**).
    pub fn is_unset(&self) -> bool {
        match self {
            FilterValue::Null(()) => true,
            FilterValue::String(s) => s.trim().is_empty(),
            FilterValue::List(items) => items.is_empty(),
            FilterValue::Integer(_)
            | FilterValue::Float(_)
            | FilterValue::Boolean(_)
            | FilterValue::Uuid(_)
            | FilterValue::Contextual(_) => false,
        }
    }

    /// Convert to string representation for SQL.
    pub fn as_string(&self) -> Option<String> {
        match self {
            FilterValue::String(s) => Some(s.clone()),
            FilterValue::Integer(i) => Some(i.to_string()),
            FilterValue::Float(f) => Some(f.to_string()),
            FilterValue::Boolean(b) => Some(b.to_string()),
            FilterValue::Uuid(u) => Some(u.to_string()),
            FilterValue::Null(()) | FilterValue::List(_) | FilterValue::Contextual(_) => None,
        }
    }

    /// Convert to integer if possible.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            FilterValue::Integer(i) => Some(*i),
            FilterValue::String(s) => s.parse().ok(),
            _ => None,
        }
    }

    /// Convert to UUID if possible.
    pub fn as_uuid(&self) -> Option<Uuid> {
        match self {
            FilterValue::Uuid(u) => Some(*u),
            FilterValue::String(s) => Uuid::parse_str(s).ok(),
            _ => None,
        }
    }

    /// Extract list of UUIDs (for category filters).
    pub fn as_uuid_list(&self) -> Vec<Uuid> {
        match self {
            FilterValue::Uuid(u) => vec![*u],
            FilterValue::List(items) => items.iter().filter_map(|v| v.as_uuid()).collect(),
            FilterValue::String(s) => Uuid::parse_str(s).map(|u| vec![u]).unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// Contextual values resolved at query time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextualValue {
    /// Current authenticated user's ID.
    CurrentUser,
    /// Current Unix timestamp (seconds since epoch).
    CurrentTime,
    /// Current date as an ISO 8601 string (`YYYY-MM-DD`).
    ///
    /// Resolves at query time using the server's local date. Use with
    /// `GreaterOrEqual`/`LessOrEqual` on date-typed JSONB fields, which
    /// store values as `"YYYY-MM-DD"` strings and compare lexicographically.
    CurrentDate,
    /// Value from URL argument (query-string parameter).
    UrlArg(String),
    /// The id of the item the current page shows (B186).
    ///
    /// `None` in [`QueryContext::current_item_id`] — a page showing no single
    /// item, such as a gather listing or the front page — makes any filter
    /// naming this resolve to a predicate the whole gather cannot satisfy,
    /// rather than to a value that would leave the filter unconstrained: a
    /// tile asking for "the other articles" must never show every article
    /// just because it was placed somewhere with no article in view.
    CurrentItem,
    /// The named field of the item the current page shows (B186), read out of
    /// [`QueryContext::current_item_fields`].
    ///
    /// Resolves the same way [`Self::CurrentItem`] does when there is no
    /// current item, and when the item carries no value for the field
    /// (absent, null or an empty list): nothing can match it, so the gather
    /// renders nothing rather than dropping the filter.
    ///
    /// Written `{"current_item_field": "tags"}` or `"current_item.fields.tags"`.
    CurrentItemField(String),
}

/// Nested sub-query specification for composite responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncludeDefinition {
    /// Child query definition.
    pub definition: QueryDefinition,

    /// Field on the parent item to match (e.g., "id").
    pub parent_field: String,

    /// Field on the child item to match (e.g., "fields.story_id").
    pub child_field: String,

    /// If true, embed as a single object; if false, embed as an array.
    #[serde(default)]
    pub singular: bool,

    /// Optional display/pagination for the child query.
    pub display: Option<QueryDisplay>,
}

/// Runtime context for query execution.
#[derive(Debug, Clone, Default)]
pub struct QueryContext {
    /// Current authenticated user's ID (None for anonymous).
    pub current_user_id: Option<Uuid>,

    /// The viewer whose access governs which items and fields the gather
    /// returns (Story 3.4). `None` is treated as an anonymous viewer — the most
    /// restrictive default — so a caller that forgets to populate it can never
    /// leak restricted content. Real request paths set it from the session
    /// (`get_user_context`); internal child gathers inherit it via the context
    /// clone. Held here (rather than as a new `execute*` parameter) so every
    /// existing gather caller keeps compiling while adopting enforcement.
    pub viewer: Option<UserContext>,

    /// URL arguments available for UrlArg resolution.
    pub url_args: HashMap<String, String>,

    /// The id of the item the current page shows (B186): the item a `tile`
    /// placed in its sidebar is rendered beside. `None` on a page that shows
    /// no single item — a gather listing, the front page, an admin screen —
    /// so [`ContextualValue::CurrentItem`] and
    /// [`ContextualValue::CurrentItemField`] have nothing to resolve to.
    pub current_item_id: Option<Uuid>,

    /// The fields of the item named by [`Self::current_item_id`], read by
    /// [`ContextualValue::CurrentItemField`]. `None` together with
    /// `current_item_id`.
    pub current_item_fields: Option<serde_json::Value>,

    /// Optional language code for translation overlay.
    ///
    /// When set to a non-default language, the gather query builder will
    /// LEFT JOIN the published translation items and COALESCE `title` and `fields` so
    /// that translated content is returned when available, falling back to
    /// the original values.
    pub language: Option<String>,

    /// The `page_at` value of the pager link the request followed (B399):
    /// where an access checked gather counts the page from. Ignored unless
    /// it was made for this very query and viewer, and its row is still
    /// where it was.
    pub page_at: Option<String>,

    /// The most rows a page may hold for this run, above the engine's own
    /// limit: the site's cap, when a visitor chose one of the page sizes the
    /// gather offers. `None` is the engine's limit.
    pub page_size_cap: Option<u32>,
}

/// Sort specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuerySort {
    /// Field to sort by.
    pub field: String,

    /// Sort direction.
    #[serde(default)]
    pub direction: SortDirection,

    /// NULL handling.
    pub nulls: Option<NullsOrder>,

    /// The joined relationship (`join` mode) to sort by; the base table when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_alias: Option<String>,

    /// Order by position in the gather's `id` "in" filter values (fixed or
    /// contextual) rather than by the field's value: a hand picked list in
    /// the order its editor chose. Only with `field: "id"`; a gather with no
    /// such filter is refused at save (`GatherService::validate_definition`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_listed: bool,
}

/// Sort direction.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

/// NULL ordering preference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NullsOrder {
    First,
    Last,
}

/// Relationship/join specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRelationship {
    /// Relationship name (used as table alias).
    pub name: String,

    /// Target table to join.
    pub target_table: String,

    /// Join type.
    #[serde(default)]
    pub join_type: JoinType,

    /// Local field for join condition.
    pub local_field: String,

    /// Foreign field for join condition.
    pub foreign_field: String,

    /// `join` (the default) or `exists`.
    #[serde(default, skip_serializing_if = "RelationshipMode::is_join")]
    pub mode: RelationshipMode,

    /// Extra conditions on the target table, resolved against this
    /// relationship's own alias. In the `ON` clause for `join`, in the
    /// subquery's `WHERE` for `exists`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<QueryFilter>,

    /// The alias `local_field` belongs to; the base table when absent. An
    /// `exists` alias here nests this relationship inside that subquery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_table: Option<String>,
}

/// How a relationship reaches its table.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RelationshipMode {
    /// A SQL join.
    #[default]
    Join,
    /// A semi join: `EXISTS (SELECT 1 ...)`. Never multiplies rows.
    Exists,
}

impl RelationshipMode {
    /// Whether this is the default mode (for `skip_serializing_if`).
    pub fn is_join(&self) -> bool {
        matches!(self, RelationshipMode::Join)
    }
}

/// SQL join types.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JoinType {
    #[default]
    Inner,
    Left,
    Right,
}

/// Display configuration for rendering results.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueryDisplay {
    /// Output format.
    #[serde(default)]
    pub format: DisplayFormat,

    /// Number of items per page. `None` (the key absent) is the site's
    /// items per page, set at `/admin/config/site` (B160): a gather that
    /// replaces a Drupal listing paged by "posts per page" leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_per_page: Option<u32>,

    /// Pager configuration.
    #[serde(default)]
    pub pager: PagerConfig,

    /// Text to show when results are empty.
    pub empty_text: Option<String>,

    /// Header content.
    pub header: Option<String>,

    /// Footer content.
    pub footer: Option<String>,

    /// Canonical URL for this query (e.g. `/conferences`).
    ///
    /// When set, the gather route handler uses this as `base_path` instead of
    /// `/gather/{query_id}`, so pager links and filter form actions stay on
    /// the friendly URL rather than the internal gather path.
    pub canonical_url: Option<String>,

    /// Route aliases that redirect to this gather query.
    ///
    /// Each route maps URL path segments to gather query parameters.
    /// Registered dynamically at startup. For example, a route with
    /// path `/topics/{slug}` can resolve the slug to a tag UUID and
    /// redirect to the gather query with that UUID as a filter value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<GatherRoute>,

    /// RSS and Atom feeds for this query, served at the path it names and its
    /// `.atom` sibling.
    ///
    /// Registered at startup by [`crate::routes::feed::build_feed_router`], and
    /// advertised in every page's head as an autodiscovery link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed: Option<GatherFeed>,

    /// The spread the results are laid out with, how each row is drawn, the
    /// kernel wrapper around them, the exposed sorts and the rows skipped
    /// (`docs/design/display.md`, section 4). Added keys of the display
    /// object (`spread`, `row`, `wrapper`, `exposed_sorts`, `offset`), each
    /// absent by default, so a release that does not know them reads the
    /// display as before and draws it by `format`.
    #[serde(flatten)]
    pub layout: DisplayLayout,
}

/// The display keys spreads added (`docs/design/display.md`, section 4),
/// flattened into [`QueryDisplay`]'s object. Every key is optional: a
/// display without `spread` is drawn as its `format` reads
/// (`crate::display::spread::effective`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayLayout {
    /// The spread and its settings.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub spread: Option<SpreadChoice>,

    /// How each row is drawn: through a lens, or as fields through looks.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub row: Option<RowChoice>,

    /// The kernel wrapper drawn around every spread.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "WrapperConfig::is_default"
    )]
    pub wrapper: WrapperConfig,

    /// The sorts a visitor may choose with `?sort=` and `?order=`, an
    /// allowlist: anything else is the gather's own sort.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub exposed_sorts: Vec<ExposedSort>,

    /// Rows skipped before the first one shown: another spread on the page
    /// already shows them.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "is_zero")]
    pub offset: u32,

    /// One cell's part of the content region, for the `sizes` of the images
    /// in it, when the spread's own does not fit how a theme lays this
    /// gather out: the grammar of `crate::display::cell_width`. Kept as
    /// stored; a value of the free text the grammar replaced is read as it
    /// was meant (`crate::display::spread::stored_cell_width`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_width: Option<serde_json::Value>,

    /// The page sizes a visitor may choose with `?per_page=`; none offers no
    /// choice (`crate::gather::page_size`).
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub page_sizes: Option<PageSizes>,

    /// The text shown when a visitor's filters match nothing; `empty_text`
    /// is the one shown when there is nothing at all.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub no_matches_text: Option<String>,

    /// The two empty texts in other languages: language code, then
    /// `empty_text` or `no_matches_text`, then the text.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub translations:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

/// The page sizes a visitor may choose between.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSizes {
    /// How many results a page may show, beside the gather's own number.
    #[serde(default)]
    pub sizes: Vec<u32>,
    /// Whether every result may be shown on one page, up to the site's cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A stored display part read leniently: the value, or its default with a
/// warning when it is not one this release knows (a key or value a later
/// release added, read after a rollback). The new display parts never make
/// a gather unreadable, because one gather that fails to parse stops the
/// rest loading (expand then contract,
/// `docs/design/upgrades-and-probes.md`, section 3).
///
/// A display read to be saved ([`QueryDisplay::from_value_strict`]) is
/// read strictly instead: a part this release cannot read is an error, so a
/// mistake is refused rather than stored as the default.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match serde_json::from_value(value) {
        Ok(parsed) => Ok(parsed),
        Err(e) if STRICT_DISPLAY_READ.with(std::cell::Cell::get) => {
            Err(serde::de::Error::custom(e))
        }
        Err(e) => {
            tracing::warn!(error = %e, "a gather display part is not one this release reads; its default is used");
            Ok(T::default())
        }
    }
}

thread_local! {
    /// Set while [`QueryDisplay::from_value_strict`] reads a display.
    static STRICT_DISPLAY_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl QueryDisplay {
    /// Read a display to be saved: as a stored display is read, except that
    /// a spread, row, wrapper, exposed sort or offset this release cannot
    /// read is an error naming it, not its default.
    pub fn from_value_strict(value: serde_json::Value) -> Result<Self, serde_json::Error> {
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                STRICT_DISPLAY_READ.with(|strict| strict.set(self.0));
            }
        }
        let _reset = Reset(STRICT_DISPLAY_READ.with(|strict| strict.replace(true)));
        serde_json::from_value(value)
    }
}

/// A spread by name with its settings, as stored. The settings are read
/// leniently against the spread's schema when drawn and checked strictly
/// when saved; any JSON is kept here so a stored value that stopped being
/// valid never makes the gather unreadable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpreadChoice {
    /// The spread's name (`list`, `grid`, `table`).
    pub name: String,
    /// Its settings, an object of setting values.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub settings: serde_json::Value,
}

/// How each row of a spread is drawn: `lens` (each row an item through a
/// lens, the first `first.count` through `first.lens`), or `fields` (each
/// row a list of values through looks). Exactly one of `lens` and
/// `fields`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RowChoice {
    /// The lens every row is drawn through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens: Option<String>,
    /// The first rows' own lens: the lead story drawn through `hero`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<FirstRows>,
    /// The values each row shows, in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<RowField>>,
    /// Whether each row drawn through its lens is one link: the title's,
    /// stretched over the card, and no other link to the item in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub card_link: bool,
}

/// The first rows of a lens spread, drawn through another lens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstRows {
    /// How many rows.
    pub count: u32,
    /// Their lens.
    pub lens: String,
}

/// One value of a `fields` row: a result key, its look and settings, and
/// its label.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowField {
    /// The row key (a projected field's result key, or a kernel column).
    pub field: String,
    /// The look; none is the column type's default look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<String>,
    /// The look's settings.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The label (a table's column heading); none is the field's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// The kernel wrapper around a spread: a title, grouping, a result summary,
/// what an empty result shows, and the pager (`docs/design/display.md`,
/// section 4, "The kernel wrapper"). Header, footer and empty text are the
/// display's own `header`, `footer` and `empty_text`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WrapperConfig {
    /// The heading over the spread, with tokens (`{term.label}`,
    /// `{term.description}`, `{argument}`, `{total}`); none is the term a
    /// term page is about, else the gather's label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Grouping, outermost first, at most [`MAX_GROUPING_LEVELS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grouping: Vec<GroupingLevel>,
    /// Whether "Showing 1 to 10 of 42" is drawn above the rows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summary: bool,
    /// Whether an empty result hides the whole spread, title and all,
    /// instead of showing the empty text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_empty: bool,
    /// The pager; none is read from `pager` (`enabled`, `style`).
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub pager: Option<PagerKind>,
    /// How many rows `show_more` shows before its button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_more_count: Option<u32>,
}

impl WrapperConfig {
    /// Whether nothing is set (for `skip_serializing_if`).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The most grouping levels a wrapper draws.
pub const MAX_GROUPING_LEVELS: usize = 3;

/// One level of grouping: rows with the same key share a heading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupingLevel {
    /// The row key grouped by (`created`, a projected field's result key,
    /// `fields.<name>`).
    pub field: String,
    /// What of the value is the key.
    #[serde(default, deserialize_with = "lenient")]
    pub transform: GroupTransform,
    /// The heading level, relative to where the spread is drawn: 2 is one
    /// level below it.
    #[serde(default = "default_group_heading")]
    pub heading_level: u8,
    /// How groups are ordered.
    #[serde(default, deserialize_with = "lenient")]
    pub order: GroupOrder,
    /// The most groups drawn; the rows of the rest follow under no heading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

fn default_group_heading() -> u8 {
    2
}

/// What of a value a group's key is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupTransform {
    /// The value itself.
    #[default]
    None,
    /// Its first letter, upper case.
    FirstLetter,
    /// A date's year.
    Year,
    /// A date's year and month.
    Month,
    /// A date's day.
    Day,
}

/// How groups are ordered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupOrder {
    /// In the order the rows first reach them (the gather's sort).
    #[default]
    Rows,
    /// By key, ascending.
    Key,
}

/// A wrapper's pager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PagerKind {
    /// No pager: the first page only.
    None,
    /// Previous, page numbers, next.
    Full,
    /// Previous and next.
    Mini,
    /// A link to the next page, which the `load_more` behaviour enhances to
    /// append the next page's rows in place.
    LoadMore,
    /// The first rows, then a button revealing the rest already on the page
    /// (`show_more` behaviour); a link to the gather's page when there are
    /// more pages.
    ShowMore,
}

impl PagerKind {
    /// The pager a display's `pager` block asks for, where the wrapper names
    /// none: none when paging is off, else its style, `infinite` read as
    /// `load_more` (there is no infinite scroll).
    pub fn from_config(pager: &PagerConfig) -> Self {
        if !pager.enabled {
            return PagerKind::None;
        }
        match pager.style {
            PagerStyle::Full => PagerKind::Full,
            PagerStyle::Mini => PagerKind::Mini,
            PagerStyle::Infinite => PagerKind::LoadMore,
        }
    }

    /// Its name, as stored.
    pub fn as_str(self) -> &'static str {
        match self {
            PagerKind::None => "none",
            PagerKind::Full => "full",
            PagerKind::Mini => "mini",
            PagerKind::LoadMore => "load_more",
            PagerKind::ShowMore => "show_more",
        }
    }
}

/// One sort a visitor may choose (`?sort=<field>&order=asc|desc`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExposedSort {
    /// The field sorted by, as a gather sort names it (`title`, `created`,
    /// `fields.<name>`).
    pub field: String,
    /// Its label in the "Sort by" choice.
    pub label: String,
    /// The directions allowed; empty allows both.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub directions: Vec<SortDirection>,
}

impl ExposedSort {
    /// Whether `direction` is allowed.
    pub fn allows(&self, direction: &SortDirection) -> bool {
        self.directions.is_empty() || self.directions.contains(direction)
    }
}

/// An RSS 2.0 and Atom 1.0 rendering of a gather query.
///
/// One declaration serves both: RSS at [`path`](Self::path), Atom at its
/// `.atom` sibling (the last segment's extension replaced, or `.atom`
/// appended when it has none), so `/rss/blog.xml` is also `/rss/blog.atom`.
///
/// Two RSS paths can derive one Atom path (`/blog/feed` and `/blog/feed.xml`
/// both give `/blog/feed.atom`). RSS and Atom paths are claimed separately,
/// gathers in query id order ([`crate::routes::feed::plan_feeds`]), so the
/// outcome is the same on every start: every declared RSS path is served
/// unless another declaration holds that same RSS path; paths of one gather
/// that derive one Atom path share it; and when two gathers derive one Atom
/// path, the first by query id serves it and the other is served as RSS only,
/// advertising no Atom URL. Every skip is logged with both gathers named.
/// Saving or importing a gather whose feed path or derived Atom path is
/// another gather's is refused
/// ([`crate::gather::GatherService::feed_path_refusals`]).
///
/// The feed carries whatever the fetching viewer's own execution of the query
/// returns, so an anonymous aggregator sees exactly what an anonymous visitor
/// would see on the query's page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GatherFeed {
    /// Absolute path the feed is served at, for example `/rss/blog.xml`.
    ///
    /// May carry one argument as a whole segment, before the last one, for
    /// example `/blog/author/{user}/feed.xml`. The argument is bound the way
    /// the gather's own page binds it: by the `display.routes` parameter
    /// mapping with the same `segment` name (see [`GatherRouteParam`]).
    pub path: String,

    /// More paths serving the same feed, each under the same rules as
    /// [`path`](Self::path). One declaration can so give a site-wide feed, a
    /// feed per author and a feed per tag:
    /// `["/blog/author/{user}/feed.xml", "/blog/tag/{tag}/feed.xml"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,

    /// Feed title. Defaults to the query's label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// Feed description. Defaults to the query's description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Number of entries to carry, clamped to the feed router's hard maximum.
    #[serde(default = "default_feed_items")]
    pub items: u32,

    /// Carry each item's whole text as well as its summary: RSS
    /// `content:encoded` and Atom `<content type="html">`, drawn through the
    /// `feed` lens the way the item page draws its fields (the body through
    /// its text format). On unless a feed says `false` (B664), so a reader
    /// shows each post in full; `false` keeps the summary alone, which sends
    /// readers to the site for the rest. Always written, true or false,
    /// wherever a gather is saved or exported, so the owner's choice is never
    /// lost: a feed saved before the value was always written reads as true.
    #[serde(default = "default_true")]
    pub full_content: bool,
}

fn default_feed_items() -> u32 {
    20
}

/// Display format options, read for one more release as a spread
/// (`crate::display::spread::effective`) and written beside `spread`.
///
/// `unformatted`, which the gather builder offered and this type could not
/// read (so saving it failed), is read as `list`; the builder writes it as
/// the `list` spread with style `plain`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DisplayFormat {
    #[default]
    Table,
    #[serde(alias = "unformatted")]
    List,
    Grid,
    /// Custom template name.
    #[serde(rename = "custom")]
    Custom(String),
}

impl DisplayFormat {
    /// Get the format as a string for template names.
    pub fn as_str(&self) -> &str {
        match self {
            DisplayFormat::Table => "table",
            DisplayFormat::List => "list",
            DisplayFormat::Grid => "grid",
            DisplayFormat::Custom(name) => name.as_str(),
        }
    }
}

/// Pager configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PagerConfig {
    /// Whether paging is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Pager style.
    #[serde(default)]
    pub style: PagerStyle,

    /// Whether to show total count.
    #[serde(default = "default_true")]
    pub show_count: bool,

    /// Count `?page=` from 0, the way Drupal's pager did: `?page=1` is the
    /// second page and the first page's link carries no `?page=` at all.
    ///
    /// For a gather that replaces a Drupal listing, so every paged link the old
    /// site published lands on the same items. Off by default, and nothing
    /// turns it on but the gather's own definition: a gather that has always
    /// counted from 1 keeps its links (B160).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zero_based: bool,
}

fn default_true() -> bool {
    true
}

impl Default for PagerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            style: PagerStyle::default(),
            show_count: true,
            zero_based: false,
        }
    }
}

/// Pager display styles.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PagerStyle {
    /// Full pager: First, Prev, page numbers, Next, Last.
    #[default]
    Full,
    /// Mini pager: Prev/Next only.
    Mini,
    /// Infinite scroll / load more.
    Infinite,
}

/// A route alias that redirects to a gather query with parameter mapping.
///
/// Registered dynamically at startup from gather query display configs.
/// For example, `/topics/{slug}` can redirect to a `by_topic` gather query
/// after resolving the slug to a tag UUID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatherRoute {
    /// URL path pattern with named segments, e.g. `/topics/{slug}`.
    pub path: String,

    /// Maps path segment names to gather query parameters.
    #[serde(default)]
    pub params: Vec<GatherRouteParam>,
}

/// A parameter mapping from a URL path segment to a gather query filter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatherRouteParam {
    /// Path segment name (matches `{name}` in the route path).
    pub segment: String,

    /// Query parameter name passed to the gather URL.
    pub param: String,

    /// When set, the path segment is a tag slug in this category.
    /// The system resolves it to a tag UUID before passing as the param value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_category: Option<String>,

    /// When `true`, the path segment is an account name. The system resolves it
    /// to the active account's id before passing it as the param value, so
    /// `/blog/author/{user}` can filter on `author_id`. An unknown or blocked
    /// account is a 404.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user: bool,
}

/// Complete gather query (definition + display + metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatherQuery {
    /// Unique query identifier.
    pub query_id: String,

    /// Human-readable label.
    pub label: String,

    /// Optional description.
    pub description: Option<String>,

    /// Query definition.
    pub definition: QueryDefinition,

    /// Display configuration.
    pub display: QueryDisplay,

    /// Owning plugin.
    pub plugin: String,

    /// Unix timestamp when created.
    #[serde(default)]
    pub created: i64,

    /// Unix timestamp when last changed.
    #[serde(default)]
    pub changed: i64,
}

/// The permission a gather without a declared one requires when it does not
/// read the `item` table (a lightweight-record gather).
///
/// An item gather's rows are filtered one by one by item access, which already
/// asks for `access content` on the published fast path. A record gather has no
/// per-row access, so without this it would be public by accident: the same
/// baseline makes a site that withdraws `access content` from a role withdraw
/// both kinds of listing, not just one.
pub const RECORD_GATHER_BASELINE_PERMISSION: &str = "access content";

/// A kernel or plugin table a gather may read as its base besides `item` and a
/// registered record type (B331): the tables behind the shipped admin
/// listings (`core.url_aliases`, `comment_admin_list`, and so on).
///
/// Each is read only by a viewer holding `permission`, the one its own admin
/// screen takes, whatever the definition declares. A declared permission is
/// required as well, never instead. These rows have no item access of their
/// own (a pending comment is not an unpublished item), so this permission is
/// the whole grant, as a plugin's allowlist is for its own tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatherEntityTable {
    /// The table a definition names in `base_table`.
    pub table: &'static str,
    /// The permission a viewer needs to read it, off a site's own host
    /// ([`Self::permission_here`]).
    pub permission: &'static str,
    /// Whether the table has a `stage_id` column. A table without one is read
    /// whole, whatever the definition's `stage_aware` says, as a plugin's own
    /// table is.
    pub staged: bool,
}

impl GatherEntityTable {
    /// The permission a viewer needs to read it here: on a site's own host the
    /// site's counterpart of the network's, as its admin screen takes there
    /// ([`crate::models::role::permission_here`]).
    pub fn permission_here(&self) -> &'static str {
        crate::models::role::permission_here(self.permission)
    }
}

/// Every [`GatherEntityTable`]. `GATHER_DENIED_TABLES` still wins over this list.
pub const GATHER_ENTITY_TABLES: &[GatherEntityTable] = &[
    GatherEntityTable {
        table: "comment",
        permission: "administer comments",
        staged: false,
    },
    GatherEntityTable {
        table: "url_alias",
        // What `/admin/structure/aliases` takes.
        permission: "administer site",
        staged: true,
    },
    GatherEntityTable {
        table: "category",
        permission: "administer categories",
        staged: false,
    },
    GatherEntityTable {
        table: "redirect",
        permission: "administer redirects",
        staged: false,
    },
    GatherEntityTable {
        table: "audit_log",
        permission: "view audit log",
        staged: false,
    },
];

/// The [`GatherEntityTable`] a definition reads, if its base is one.
pub fn gather_entity_table(definition: &QueryDefinition) -> Option<&'static GatherEntityTable> {
    if definition.record_type.is_some() {
        return None;
    }
    GATHER_ENTITY_TABLES
        .iter()
        .find(|entity| entity.table == definition.base_table)
}

impl GatherQuery {
    /// The permission a viewer must hold to run this gather, if any.
    ///
    /// The declared `definition.access.permission` when there is one; otherwise
    /// the table's own permission for a [`GatherEntityTable`];
    /// otherwise [`RECORD_GATHER_BASELINE_PERMISSION`] for a gather that does
    /// not read the `item` table; otherwise none. A blank declared permission
    /// counts as none declared. An entity table's permission is also enforced
    /// when the gather runs, so a declared one adds to it and never replaces it.
    pub fn required_permission(&self) -> Option<&str> {
        let declared = self
            .definition
            .access
            .as_ref()
            .and_then(|access| access.permission.as_deref())
            .map(str::trim)
            .filter(|permission| !permission.is_empty());
        let entity = gather_entity_table(&self.definition).map(GatherEntityTable::permission_here);
        declared.or(entity).or_else(|| {
            let reads_items =
                self.definition.record_type.is_none() && self.definition.base_table == "item";
            (!reads_items).then_some(RECORD_GATHER_BASELINE_PERMISSION)
        })
    }
}

impl Default for GatherQuery {
    fn default() -> Self {
        Self {
            query_id: String::new(),
            label: String::new(),
            description: None,
            definition: QueryDefinition::default(),
            display: QueryDisplay::default(),
            plugin: crate::plugin::names::CORE.to_string(),
            created: 0,
            changed: 0,
        }
    }
}

/// Result from executing a gather query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatherResult {
    /// Query results as JSON values.
    pub items: Vec<serde_json::Value>,

    /// Total count (before paging).
    pub total: u64,

    /// Current page number (1-indexed).
    pub page: u32,

    /// Items per page.
    pub per_page: u32,

    /// Total number of pages.
    pub total_pages: u32,

    /// Whether there's a next page.
    pub has_next: bool,

    /// Whether there's a previous page.
    pub has_prev: bool,

    /// Access-capped signal (Story 3.4 / D-26). `true` when the over-fetch
    /// backfill hit its hard scan cap before filling the page for this viewer —
    /// i.e. more results may exist beyond the access-scan bound but were not
    /// scanned (a deliberate request-amplification/DoS bound, not an error). An
    /// under-filled page with `access_capped = true` means "capped"; with
    /// `false` it means "genuinely no more".
    #[serde(default)]
    pub access_capped: bool,

    /// Whether `total` is only a lower bound (B399): the access pass counts
    /// at most its scan cap of candidates a request, and stopped there before
    /// they ran out. `total_pages` is then at least the pages counted, and
    /// `has_next` says whether to offer the next one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub total_is_lower_bound: bool,

    /// The `page_at` value a pager link to each of these pages carries
    /// (B399): where the access pass counts that page from, so a reader can
    /// page past the scan cap. A page not listed is linked by number alone.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub page_at: std::collections::BTreeMap<u32, String>,

    /// The `page_at` value of the "next" link when it asks for this page
    /// again (B399): the scan's budget ran out before this page's first row,
    /// and the link counts on from where it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,

    /// Set when the gather paged by cursor (a tag page, BG11 part 7): the
    /// `page_at` values of its "previous" and "next" links. Such a page has
    /// no page number and no total: `total` is only the rows shown, a lower
    /// bound, and no pager lists pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<CursorLinks>,

    /// The item each of `items` is of, in order, whatever the gather shows as
    /// `id`. Empty for a gather that is not over content items. For the
    /// kernel's own use, never serialized.
    #[serde(skip)]
    pub(crate) item_ids: Vec<uuid::Uuid>,
}

/// The links of a page read by cursor ([`GatherResult::cursor`]): the
/// `page_at` value of each, when there is one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorLinks {
    /// The page before this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    /// The page after this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

impl GatherResult {
    /// Create a new result with paging calculations.
    pub fn new(items: Vec<serde_json::Value>, total: u64, page: u32, per_page: u32) -> Self {
        let total_pages = if per_page > 0 {
            ((total as f64) / (per_page as f64)).ceil() as u32
        } else {
            1
        };

        Self {
            items,
            total,
            page,
            per_page,
            total_pages,
            has_next: page < total_pages,
            has_prev: page > 1,
            access_capped: false,
            total_is_lower_bound: false,
            page_at: std::collections::BTreeMap::new(),
            retry_at: None,
            cursor: None,
            item_ids: Vec::new(),
        }
    }

    /// Say which item each row is of ([`Self::item_ids`]).
    #[must_use]
    pub(crate) fn with_item_ids(mut self, item_ids: Vec<uuid::Uuid>) -> Self {
        self.item_ids = item_ids;
        self
    }

    /// Set what the access pass learned about paging (B399): whether the
    /// total is a lower bound, the page a "next" link asks for (this page
    /// again when it continues it, with `retry_at`), and the `page_at` of
    /// the pages around this one, the next included. `total_pages` stays
    /// the pages the total fills: with a lower bound it is only what is
    /// known, and `has_next` says whether to offer more.
    #[must_use]
    pub fn with_access_paging(
        mut self,
        total_is_lower_bound: bool,
        next: Option<u32>,
        retry_at: Option<String>,
        page_at: std::collections::BTreeMap<u32, String>,
    ) -> Self {
        self.total_is_lower_bound = total_is_lower_bound;
        self.page_at = page_at;
        self.has_next = next.is_some();
        self.retry_at = retry_at.filter(|_| next == Some(self.page));
        self
    }

    /// A page read by cursor (BG11 part 7): `items` are the page, with links
    /// to the pages either side; no page number and no total. `total` is the
    /// rows shown, marked a lower bound.
    #[must_use]
    pub fn by_cursor(items: Vec<serde_json::Value>, per_page: u32, links: CursorLinks) -> Self {
        let shown = items.len() as u64;
        let mut result = Self::new(items, shown, 1, per_page);
        result.total_pages = 1;
        result.total_is_lower_bound = true;
        result.has_prev = links.prev.is_some();
        result.has_next = links.next.is_some();
        result.cursor = Some(links);
        result
    }

    /// Set the access-capped signal (Story 3.4 / D-26), consuming and returning
    /// `self` for a fluent call after [`Self::new`].
    #[must_use]
    pub fn with_access_capped(mut self, capped: bool) -> Self {
        self.access_capped = capped;
        self
    }

    /// Create an empty result.
    #[allow(dead_code)]
    pub fn empty(page: u32, per_page: u32) -> Self {
        Self {
            items: Vec::new(),
            total: 0,
            page,
            per_page,
            total_pages: 0,
            has_next: false,
            has_prev: false,
            access_capped: false,
            total_is_lower_bound: false,
            page_at: std::collections::BTreeMap::new(),
            retry_at: None,
            cursor: None,
            item_ids: Vec::new(),
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {

    fn gather(definition: serde_json::Value) -> GatherQuery {
        serde_json::from_value(serde_json::json!({
            "query_id": "q",
            "label": "Q",
            "description": null,
            "definition": definition,
            "display": {},
            "plugin": "core"
        }))
        .unwrap()
    }

    #[test]
    fn an_item_gather_declaring_nothing_requires_nothing() {
        assert_eq!(gather(serde_json::json!({})).required_permission(), None);
    }

    #[test]
    fn a_declared_permission_is_required() {
        let q = gather(serde_json::json!({"access": {"permission": "view devices"}}));
        assert_eq!(q.required_permission(), Some("view devices"));
        let q = gather(serde_json::json!({
            "record_type": "ng_device_state",
            "access": {"permission": "view devices"}
        }));
        assert_eq!(q.required_permission(), Some("view devices"));
    }

    #[test]
    fn a_blank_declared_permission_counts_as_none() {
        let q = gather(serde_json::json!({"access": {"permission": "  "}}));
        assert_eq!(q.required_permission(), None);
        let q = gather(serde_json::json!({"access": {}}));
        assert_eq!(q.required_permission(), None);
    }

    #[test]
    fn a_record_gather_declaring_nothing_requires_the_baseline() {
        let q = gather(serde_json::json!({"record_type": "ng_device_state"}));
        assert_eq!(
            q.required_permission(),
            Some(RECORD_GATHER_BASELINE_PERMISSION)
        );
        let q = gather(serde_json::json!({"base_table": "ng_devices"}));
        assert_eq!(
            q.required_permission(),
            Some(RECORD_GATHER_BASELINE_PERMISSION)
        );
    }

    #[test]
    fn an_entity_table_gather_requires_its_admin_permission() {
        for (table, permission) in [
            ("comment", "administer comments"),
            ("url_alias", "administer site"),
            ("category", "administer categories"),
            ("redirect", "administer redirects"),
            ("audit_log", "view audit log"),
        ] {
            let q = gather(serde_json::json!({"base_table": table}));
            assert_eq!(q.required_permission(), Some(permission), "{table}");
        }
        assert_eq!(GATHER_ENTITY_TABLES.len(), 5);
        // A declared one is what the page asks for; the table's own is
        // enforced again when the gather runs.
        let q = gather(serde_json::json!({
            "base_table": "comment",
            "access": {"permission": "view moderation"}
        }));
        assert_eq!(q.required_permission(), Some("view moderation"));
    }

    #[test]
    fn access_is_left_out_of_a_definition_that_declares_none() {
        let json = serde_json::to_value(QueryDefinition::default()).unwrap();
        assert!(json.get("access").is_none(), "{json}");
        let q = gather(serde_json::json!({"access": {"permission": "view devices"}}));
        let json = serde_json::to_value(&q.definition).unwrap();
        assert_eq!(json["access"]["permission"], "view devices");
    }

    use super::*;

    fn field(name: &str, label: Option<&str>) -> QueryField {
        QueryField {
            field_name: name.to_string(),
            table_alias: None,
            label: label.map(str::to_string),
        }
    }

    #[test]
    fn a_plain_column_is_keyed_by_its_name_even_when_it_has_a_label() {
        // The builder projects a plain column unaliased, so its label never
        // reaches the row. Reading the row by the label was what dropped a
        // labelled column's values on the floor.
        let f = field("title", Some("Conference"));
        assert_eq!(f.result_key(), "title");
        assert_eq!(f.display_label(), "Conference");
    }

    #[test]
    fn a_jsonb_field_is_keyed_by_its_label_when_it_has_one() {
        // A `fields.` projection IS aliased, to its label when set.
        let labelled = field("fields.field_city", Some("City"));
        assert_eq!(labelled.result_key(), "City");
        assert_eq!(labelled.display_label(), "City");

        let bare = field("fields.field_city", None);
        assert_eq!(bare.result_key(), "field_city");
        assert_eq!(bare.display_label(), "fields.field_city");
    }

    #[test]
    fn query_definition_defaults() {
        let def = QueryDefinition::default();
        assert_eq!(def.base_table, "item");
        assert!(def.filters.is_empty());
        assert!(def.sorts.is_empty());
    }

    #[test]
    fn filter_value_conversions() {
        let str_val = FilterValue::String("hello".to_string());
        assert_eq!(str_val.as_string(), Some("hello".to_string()));

        let int_val = FilterValue::Integer(42);
        assert_eq!(int_val.as_i64(), Some(42));

        let uuid = Uuid::nil();
        let uuid_val = FilterValue::Uuid(uuid);
        assert_eq!(uuid_val.as_uuid(), Some(uuid));

        let null_val = FilterValue::Null(());
        assert!(null_val.is_null());
        assert_eq!(null_val.as_string(), None);
        assert_eq!(null_val.as_i64(), None);
        assert_eq!(null_val.as_uuid(), None);
        assert!(null_val.as_uuid_list().is_empty());
    }

    #[test]
    fn filter_value_null_roundtrip() {
        let null_val = FilterValue::Null(());
        let json = serde_json::to_value(&null_val).unwrap();
        assert!(json.is_null());
        let parsed: FilterValue = serde_json::from_value(json).unwrap();
        assert!(parsed.is_null());
    }

    /// A gather's arguments are every `url_arg` a read resolves: in its
    /// filters and in its relationships' conditions.
    #[test]
    fn declared_arguments_include_relationship_conditions() {
        let query = gather(serde_json::json!({
            "base_table": "item",
            "filters": [
                { "field": "status", "operator": "equals", "value": { "url_arg": "status" } }
            ],
            "relationships": [{
                "name": "author",
                "target_table": "users",
                "local_field": "author_id",
                "foreign_field": "id",
                "conditions": [
                    { "field": "name", "operator": "equals", "value": { "url_arg": "author" } }
                ]
            }]
        }));
        let names: Vec<String> = query.definition.declared_arguments().into_iter().collect();
        assert_eq!(names, ["author", "status"]);
    }

    #[test]
    fn filter_value_null_in_filter_deserializes() {
        // Matches the exact JSON from audit_log and comments plugin migrations
        let json = r#"{
            "field": "status",
            "operator": "equals",
            "value": null,
            "exposed": true,
            "exposed_label": "Status"
        }"#;
        let filter: QueryFilter = serde_json::from_str(json).unwrap();
        assert!(filter.value.is_null());
        assert!(filter.exposed);
    }

    #[test]
    fn filter_value_contextual_roundtrip() {
        // Contextual values must survive serialization round-trip
        let val = FilterValue::Contextual(ContextualValue::CurrentUser);
        let json = serde_json::to_value(&val).unwrap();
        let parsed: FilterValue = serde_json::from_value(json).unwrap();
        match parsed {
            FilterValue::Contextual(ContextualValue::CurrentUser) => {}
            other => panic!("expected Contextual(CurrentUser), got {other:?}"),
        }

        let val2 = FilterValue::Contextual(ContextualValue::UrlArg("cat".into()));
        let json2 = serde_json::to_value(&val2).unwrap();
        let parsed2: FilterValue = serde_json::from_value(json2).unwrap();
        match parsed2 {
            FilterValue::Contextual(ContextualValue::UrlArg(ref s)) if s == "cat" => {}
            other => panic!("expected Contextual(UrlArg(\"cat\")), got {other:?}"),
        }
    }

    #[test]
    fn current_item_contextual_values_are_the_wire_shape_a_site_writes() {
        // `{"field": "id", "operator": "not_equals", "value": "current_item"}`:
        // a bare string, the same shape `"current_user"` already takes.
        let filter: QueryFilter = serde_json::from_value(serde_json::json!({
            "field": "id",
            "operator": "not_equals",
            "value": "current_item",
        }))
        .unwrap();
        match filter.value {
            FilterValue::Contextual(ContextualValue::CurrentItem) => {}
            other => panic!("expected Contextual(CurrentItem), got {other:?}"),
        }

        // The named field of the current item: `{"current_item_field": "tags"}`,
        // the same tagged-object shape `{"url_arg": "..."}` already takes.
        let filter: QueryFilter = serde_json::from_value(serde_json::json!({
            "field": "fields.tags",
            "operator": "has_any_tag",
            "value": { "current_item_field": "tags" },
        }))
        .unwrap();
        match filter.value {
            FilterValue::Contextual(ContextualValue::CurrentItemField(ref name)) => {
                assert_eq!(name, "tags");
            }
            other => panic!("expected Contextual(CurrentItemField), got {other:?}"),
        }

        // The same, written as the dotted string `"current_item.fields.tags"`.
        let filter: QueryFilter = serde_json::from_value(serde_json::json!({
            "field": "fields.tags",
            "operator": "has_any_tag",
            "value": "current_item.fields.tags",
        }))
        .unwrap();
        match filter.value {
            FilterValue::Contextual(ContextualValue::CurrentItemField(ref name)) => {
                assert_eq!(name, "tags");
            }
            other => panic!("expected Contextual(CurrentItemField), got {other:?}"),
        }
        // It survives a round trip, in the tagged spelling.
        let round: FilterValue =
            serde_json::from_value(serde_json::to_value(&filter.value).unwrap()).unwrap();
        assert!(matches!(
            round,
            FilterValue::Contextual(ContextualValue::CurrentItemField(ref n)) if n == "tags"
        ));

        // Other strings stay plain strings: a bare prefix, or any other text.
        for text in ["current_item.fields.", "current_item.title", "hello"] {
            let value: FilterValue = serde_json::from_value(serde_json::json!(text)).unwrap();
            assert!(
                matches!(value, FilterValue::String(ref s) if s == text),
                "{text}: {value:?}"
            );
        }
    }

    #[test]
    fn filter_value_uuid_list() {
        let uuid1 = Uuid::nil();
        let uuid2 = Uuid::now_v7();

        let single = FilterValue::Uuid(uuid1);
        assert_eq!(single.as_uuid_list().len(), 1);

        let list = FilterValue::List(vec![FilterValue::Uuid(uuid1), FilterValue::Uuid(uuid2)]);
        assert_eq!(list.as_uuid_list().len(), 2);
    }

    #[test]
    fn filter_value_uuid_only_accepts_canonical_spelling() {
        // Must contain hex letters so the uppercase spelling actually
        // differs from the canonical one (unlike `Uuid::nil()`, all zeros).
        let uuid = Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap();

        // Canonical lowercase hyphenated spelling deserializes as `Uuid`.
        let canonical = serde_json::json!(uuid.to_string());
        match serde_json::from_value::<FilterValue>(canonical).unwrap() {
            FilterValue::Uuid(parsed) => assert_eq!(parsed, uuid),
            other => panic!("expected Uuid, got {other:?}"),
        }

        // Every other spelling falls through to `String`, holding the exact
        // text it was written as.
        let unhyphenated = uuid.simple().to_string();
        match serde_json::from_value::<FilterValue>(serde_json::json!(unhyphenated)).unwrap() {
            FilterValue::String(s) => assert_eq!(s, unhyphenated),
            other => panic!("expected String, got {other:?}"),
        }

        let uppercase = uuid.to_string().to_uppercase();
        match serde_json::from_value::<FilterValue>(serde_json::json!(uppercase)).unwrap() {
            FilterValue::String(s) => assert_eq!(s, uppercase),
            other => panic!("expected String, got {other:?}"),
        }

        let braced = format!("{{{uuid}}}");
        match serde_json::from_value::<FilterValue>(serde_json::json!(braced)).unwrap() {
            FilterValue::String(s) => assert_eq!(s, braced),
            other => panic!("expected String, got {other:?}"),
        }

        let urn = format!("urn:uuid:{uuid}");
        match serde_json::from_value::<FilterValue>(serde_json::json!(urn)).unwrap() {
            FilterValue::String(s) => assert_eq!(s, urn),
            other => panic!("expected String, got {other:?}"),
        }
    }

    #[test]
    fn filter_operator_serialization() {
        let op = FilterOperator::HasTagOrDescendants;
        let json = serde_json::to_string(&op).unwrap();
        assert_eq!(json, "\"has_tag_or_descendants\"");

        let parsed: FilterOperator = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, FilterOperator::HasTagOrDescendants);
    }

    #[test]
    fn query_display_defaults() {
        let display = QueryDisplay::default();
        assert_eq!(
            display.items_per_page, None,
            "no size of its own: the site's"
        );
        assert!(display.pager.enabled);
    }

    #[test]
    fn gather_result_paging() {
        let result = GatherResult::new(vec![serde_json::json!({"id": 1})], 25, 2, 10);

        assert_eq!(result.total, 25);
        assert_eq!(result.page, 2);
        assert_eq!(result.total_pages, 3);
        assert!(result.has_next);
        assert!(result.has_prev);
    }

    #[test]
    fn gather_result_last_page() {
        let result = GatherResult::new(vec![], 25, 3, 10);

        assert!(!result.has_next);
        assert!(result.has_prev);
    }

    #[test]
    fn gather_result_single_page() {
        let result = GatherResult::new(vec![], 5, 1, 10);

        assert!(!result.has_next);
        assert!(!result.has_prev);
        assert_eq!(result.total_pages, 1);
    }

    #[test]
    fn query_definition_serialization() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            record_type: None,
            access: None,
            network_wide: false,
            kinds: Vec::new(),
            item_type: Some("blog".to_string()),
            fields: vec![QueryField {
                field_name: "title".to_string(),
                table_alias: None,
                label: Some("Title".to_string()),
            }],
            filters: vec![QueryFilter {
                table_alias: None,
                field: "status".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::Integer(1),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "created".to_string(),
                direction: SortDirection::Desc,
                nulls: None,
            }],
            relationships: vec![],
            includes: HashMap::new(),
            stage_aware: true,
            relevance_order: None,
            filter_groups: Vec::new(),
            aggregation: Default::default(),
        };

        let json = serde_json::to_string(&def).unwrap();
        let parsed: QueryDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.item_type, Some("blog".to_string()));
    }

    #[test]
    fn include_definition_serde_roundtrip() {
        let include = IncludeDefinition {
            definition: QueryDefinition {
                item_type: Some("article".to_string()),
                ..Default::default()
            },
            parent_field: "id".to_string(),
            child_field: "fields.story_id".to_string(),
            singular: false,
            display: None,
        };

        let json = serde_json::to_string(&include).unwrap();
        let parsed: IncludeDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.parent_field, "id");
        assert_eq!(parsed.child_field, "fields.story_id");
        assert!(!parsed.singular);
        assert_eq!(parsed.definition.item_type, Some("article".to_string()));
    }

    #[test]
    fn include_definition_singular_roundtrip() {
        let include = IncludeDefinition {
            definition: QueryDefinition {
                item_type: Some("reaction".to_string()),
                ..Default::default()
            },
            parent_field: "id".to_string(),
            child_field: "fields.item_id".to_string(),
            singular: true,
            display: None,
        };

        let json = serde_json::to_string(&include).unwrap();
        let parsed: IncludeDefinition = serde_json::from_str(&json).unwrap();
        assert!(parsed.singular);
    }

    #[test]
    fn query_definition_with_includes_roundtrip() {
        let mut includes = HashMap::new();
        includes.insert(
            "articles".to_string(),
            IncludeDefinition {
                definition: QueryDefinition {
                    item_type: Some("article".to_string()),
                    ..Default::default()
                },
                parent_field: "id".to_string(),
                child_field: "fields.story_id".to_string(),
                singular: false,
                display: None,
            },
        );

        let def = QueryDefinition {
            item_type: Some("story".to_string()),
            includes,
            ..Default::default()
        };

        let json = serde_json::to_string(&def).unwrap();
        let parsed: QueryDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.includes.len(), 1);
        assert!(parsed.includes.contains_key("articles"));
    }

    #[test]
    fn query_definition_without_includes_deserializes() {
        // Backward compatibility: JSON without "includes" should parse fine
        let json = r#"{"item_type":"blog"}"#;
        let parsed: QueryDefinition = serde_json::from_str(json).unwrap();
        assert!(parsed.includes.is_empty());
        assert_eq!(parsed.item_type, Some("blog".to_string()));
    }

    // ── Plugin migration JSON validation ──────────────────────────────
    // These tests embed the exact JSON payloads from plugin SQL migrations
    // to catch serde mismatches before they reach the database.
    //
    // IMPORTANT: If you change a SQL migration's JSON, update the matching
    // test here. If you change the Rust types, check that the SQL still
    // deserializes correctly by running these tests.
    //
    // LIMITATIONS:
    // - These are serde-level tests only. The actual SQL (ON CONFLICT clauses,
    //   column names, gen_random_uuid() calls) is not tested here — that
    //   requires integration tests against a real PostgreSQL instance.
    // - Field references in filters/sorts (e.g., "fields.display_name") are
    //   not validated against content type definitions. A typo would produce
    //   NULL comparisons at query time, not a test failure here.

    #[test]
    fn blog_listing_definition_deserializes() {
        let json = r#"{
            "base_table": "item",
            "item_type": "blog",
            "fields": [],
            "filters": [
                {"field": "status", "operator": "equals", "value": 1, "exposed": false, "exposed_label": null}
            ],
            "sorts": [
                {"field": "created", "direction": "desc", "nulls": null}
            ],
            "relationships": [],
            "includes": {}
        }"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert_eq!(def.item_type, Some("blog".into()));
        assert_eq!(def.filters.len(), 1);
        assert_eq!(def.filters[0].operator, FilterOperator::Equals);
        assert_eq!(def.sorts[0].direction, SortDirection::Desc);
    }

    #[test]
    fn blog_listing_display_deserializes() {
        let json = r#"{
            "format": "list",
            "items_per_page": 10,
            "pager": {"enabled": true, "style": "full", "show_count": true},
            "empty_text": "No blog posts yet.",
            "header": null,
            "footer": null
        }"#;
        let display: QueryDisplay = serde_json::from_str(json).unwrap();
        assert_eq!(display.format, DisplayFormat::List);
        assert_eq!(display.items_per_page, Some(10));
    }

    #[test]
    fn a_record_listing_definition_deserializes() {
        let json = r#"{
            "base_table": "item",
            "item_type": "sample_device",
            "fields": [],
            "filters": [
                {"field": "status", "operator": "equals", "value": 1, "exposed": false, "exposed_label": null},
                {"field": "fields.state", "operator": "contains", "value": "", "exposed": true, "exposed_label": "State"},
                {"field": "fields.device_type", "operator": "contains", "value": "", "exposed": true, "exposed_label": "Device Type"},
                {"field": "fields.owner_id", "operator": "contains", "value": "", "exposed": true, "exposed_label": "Owner"}
            ],
            "sorts": [
                {"field": "fields.display_name", "direction": "asc", "nulls": null}
            ],
            "relationships": [],
            "includes": {}
        }"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert_eq!(def.item_type, Some("sample_device".into()));
        assert_eq!(def.filters.len(), 4);
        // owner_id uses Contains (not Equals) so empty default = LIKE '%%' = match all.
        // Equals with empty string would match only literal empty, breaking the listing.
        assert_eq!(def.filters[3].operator, FilterOperator::Contains);
        assert_eq!(def.sorts[0].direction, SortDirection::Asc);
    }

    // Note: GreaterOrEqual/LessOrEqual on `fields.timestamp` produce SQL like
    // `item.fields->>'timestamp' >= 0`. PostgreSQL implicitly casts the text
    // result of ->> to numeric for comparison. This works reliably for integer
    // JSONB values but is not covered by unit tests — it requires an integration
    // test with a real database.
    #[test]
    fn a_timestamped_log_definition_deserializes() {
        let json = r#"{
            "base_table": "item",
            "item_type": "sample_event",
            "fields": [],
            "filters": [
                {"field": "status", "operator": "equals", "value": 1, "exposed": false, "exposed_label": null},
                {"field": "fields.timestamp", "operator": "greater_or_equal", "value": 0, "exposed": true, "exposed_label": "After"},
                {"field": "fields.timestamp", "operator": "less_or_equal", "value": 4102444800, "exposed": true, "exposed_label": "Before"}
            ],
            "sorts": [
                {"field": "fields.timestamp", "direction": "desc", "nulls": null}
            ],
            "relationships": [],
            "includes": {}
        }"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert_eq!(def.item_type, Some("sample_event".into()));
        assert_eq!(def.filters[1].operator, FilterOperator::GreaterOrEqual);
        assert_eq!(def.filters[2].operator, FilterOperator::LessOrEqual);
    }

    #[test]
    fn argus_story_list_definition_with_includes_deserializes() {
        let json = r#"{
            "base_table": "item",
            "item_type": "argus_story",
            "fields": [],
            "filters": [
                {"field": "status", "operator": "equals", "value": 1, "exposed": false, "exposed_label": null},
                {"field": "fields.field_active", "operator": "equals", "value": true, "exposed": false, "exposed_label": null}
            ],
            "sorts": [
                {"field": "fields.field_relevance_score", "direction": "desc", "nulls": null}
            ],
            "relationships": [],
            "includes": {
                "articles": {
                    "definition": {
                        "base_table": "item",
                        "item_type": "argus_article",
                        "fields": [],
                        "filters": [
                            {"field": "status", "operator": "equals", "value": 1, "exposed": false, "exposed_label": null}
                        ],
                        "sorts": [
                            {"field": "fields.field_relevance_score", "direction": "desc", "nulls": null}
                        ],
                        "relationships": [],
                        "includes": {}
                    },
                    "parent_field": "id",
                    "child_field": "fields.field_story_id",
                    "singular": false,
                    "display": {
                        "format": "list",
                        "items_per_page": 10,
                        "pager": {"enabled": false, "style": "full", "show_count": false},
                        "empty_text": "No articles yet.",
                        "header": null,
                        "footer": null
                    }
                }
            }
        }"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert_eq!(def.item_type, Some("argus_story".into()));
        assert_eq!(def.includes.len(), 1);
        let articles = &def.includes["articles"];
        assert_eq!(articles.parent_field, "id");
        assert_eq!(articles.child_field, "fields.field_story_id");
        assert!(!articles.singular);
        assert_eq!(articles.definition.item_type, Some("argus_article".into()));
    }

    #[test]
    fn a_record_listing_display_deserializes() {
        let json = r#"{
            "format": "table",
            "items_per_page": 50,
            "pager": {"enabled": true, "style": "full", "show_count": true},
            "empty_text": "No devices found.",
            "header": null,
            "footer": null
        }"#;
        let display: QueryDisplay = serde_json::from_str(json).unwrap();
        assert_eq!(display.format, DisplayFormat::Table);
        assert_eq!(display.items_per_page, Some(50));
    }

    #[test]
    fn a_timestamped_log_display_deserializes() {
        let json = r#"{
            "format": "table",
            "items_per_page": 100,
            "pager": {"enabled": true, "style": "full", "show_count": true},
            "empty_text": "No events recorded.",
            "header": null,
            "footer": null
        }"#;
        let display: QueryDisplay = serde_json::from_str(json).unwrap();
        assert_eq!(display.format, DisplayFormat::Table);
        assert_eq!(display.items_per_page, Some(100));
    }

    #[test]
    fn argus_story_list_display_deserializes() {
        let json = r#"{
            "format": "list",
            "items_per_page": 20,
            "pager": {"enabled": true, "style": "full", "show_count": true},
            "empty_text": "No active stories.",
            "header": null,
            "footer": null
        }"#;
        let display: QueryDisplay = serde_json::from_str(json).unwrap();
        assert_eq!(display.format, DisplayFormat::List);
        assert_eq!(display.items_per_page, Some(20));
    }

    #[test]
    fn argus_feed_list_display_deserializes() {
        let json = r#"{
            "format": "table",
            "items_per_page": 20,
            "pager": {"enabled": true, "style": "full", "show_count": true},
            "empty_text": "No feeds configured.",
            "header": null,
            "footer": null
        }"#;
        let display: QueryDisplay = serde_json::from_str(json).unwrap();
        assert_eq!(display.format, DisplayFormat::Table);
        assert_eq!(display.items_per_page, Some(20));
    }

    #[test]
    fn argus_feed_list_definition_deserializes() {
        let json = r#"{
            "base_table": "item",
            "item_type": "argus_feed",
            "fields": [],
            "filters": [
                {"field": "status", "operator": "equals", "value": 1, "exposed": false, "exposed_label": null}
            ],
            "sorts": [
                {"field": "fields.field_name", "direction": "asc", "nulls": null}
            ],
            "relationships": [],
            "includes": {}
        }"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert_eq!(def.item_type, Some("argus_feed".into()));
        assert_eq!(def.sorts[0].direction, SortDirection::Asc);
    }

    // ── ExposedWidget serde ───────────────────────────────────────────

    #[test]
    fn exposed_widget_defaults_to_text_when_key_absent() {
        // Existing query definitions without a "widget" key must deserialize
        // to the Text variant so nothing breaks.
        let json = r#"{"field":"status","operator":"equals","value":1,"exposed":false,"exposed_label":null}"#;
        let filter: QueryFilter = serde_json::from_str(json).unwrap();
        assert_eq!(filter.widget, ExposedWidget::Text);
    }

    #[test]
    fn exposed_widget_boolean_roundtrip() {
        let json = r#"{"type":"boolean"}"#;
        let w: ExposedWidget = serde_json::from_str(json).unwrap();
        assert_eq!(w, ExposedWidget::Boolean);

        let back = serde_json::to_string(&w).unwrap();
        assert_eq!(back, r#"{"type":"boolean"}"#);
    }

    #[test]
    fn exposed_widget_category_select_roundtrip() {
        let json = r#"{"type":"category_select","category":"topic"}"#;
        let w: ExposedWidget = serde_json::from_str(json).unwrap();
        assert_eq!(
            w,
            ExposedWidget::CategorySelect {
                category: "topic".to_string()
            }
        );

        let back = serde_json::to_string(&w).unwrap();
        assert!(back.contains("category_select"));
        assert!(back.contains("topic"));
    }

    #[test]
    fn exposed_widget_dynamic_options_roundtrip() {
        let json = r#"{"type":"dynamic_options","source_field":"fields.field_country"}"#;
        let w: ExposedWidget = serde_json::from_str(json).unwrap();
        match &w {
            ExposedWidget::DynamicOptions {
                source_field,
                autocomplete_threshold,
            } => {
                assert_eq!(source_field, "fields.field_country");
                assert_eq!(*autocomplete_threshold, 30); // default
            }
            other => panic!("expected DynamicOptions, got {other:?}"),
        }

        let back = serde_json::to_string(&w).unwrap();
        assert!(back.contains("dynamic_options"));
    }

    #[test]
    fn exposed_widget_dynamic_options_custom_threshold() {
        let json =
            r#"{"type":"dynamic_options","source_field":"fields.lang","autocomplete_threshold":5}"#;
        let w: ExposedWidget = serde_json::from_str(json).unwrap();
        match w {
            ExposedWidget::DynamicOptions {
                autocomplete_threshold,
                ..
            } => assert_eq!(autocomplete_threshold, 5),
            other => panic!("expected DynamicOptions, got {other:?}"),
        }
    }

    #[test]
    fn exposed_widget_is_text_returns_correct_values() {
        assert!(ExposedWidget::Text.is_text());
        assert!(!ExposedWidget::Boolean.is_text());
        assert!(
            !ExposedWidget::CategorySelect {
                category: "x".into()
            }
            .is_text()
        );
        assert!(
            !ExposedWidget::DynamicOptions {
                source_field: "fields.x".into(),
                autocomplete_threshold: 30,
            }
            .is_text()
        );
    }

    #[test]
    fn query_filter_text_widget_not_serialized() {
        // The Text widget should be omitted from JSON output (skip_serializing_if)
        // to keep existing query definitions compact.
        let filter = QueryFilter {
            table_alias: None,
            field: "status".to_string(),
            operator: FilterOperator::Equals,
            value: FilterValue::Integer(1),
            exposed: false,
            exposed_label: None,
            widget: ExposedWidget::Text,
        };
        let json = serde_json::to_string(&filter).unwrap();
        assert!(
            !json.contains("widget"),
            "Text widget should not appear: {json}"
        );
    }

    #[test]
    fn query_filter_non_text_widget_is_serialized() {
        let filter = QueryFilter {
            table_alias: None,
            field: "field_online".to_string(),
            operator: FilterOperator::Equals,
            value: FilterValue::Null(()),
            exposed: true,
            exposed_label: Some("Online Only".to_string()),
            widget: ExposedWidget::Boolean,
        };
        let json = serde_json::to_string(&filter).unwrap();
        assert!(
            json.contains("widget"),
            "Boolean widget should appear: {json}"
        );
        assert!(json.contains("boolean"));
    }

    /// Bug 4: the builder once offered "Unformatted", which no reader knew,
    /// so the save was refused. It reads as the list format now.
    #[test]
    fn unformatted_reads_as_the_list_format() {
        let display: QueryDisplay =
            serde_json::from_value(serde_json::json!({"format": "unformatted"})).unwrap();
        assert_eq!(display.format, DisplayFormat::List);
        // It writes back as `list`, which the previous release reads.
        let json = serde_json::to_value(&display).unwrap();
        assert_eq!(json["format"], "list");
    }

    #[test]
    fn spread_and_row_round_trip_beside_the_format() {
        let raw = serde_json::json!({
            "format": "grid",
            "spread": {"name": "grid", "settings": {"columns": {"base": 2, "lg": 4}}},
            "row": {"lens": "card"},
            "wrapper": {"title": "Latest {total}", "pager": "load_more"},
            "offset": 2
        });
        let display: QueryDisplay = serde_json::from_value(raw).unwrap();
        let spread = display.layout.spread.as_ref().unwrap();
        assert_eq!(spread.name, "grid");
        assert_eq!(
            display.layout.row.as_ref().unwrap().lens.as_deref(),
            Some("card")
        );
        assert_eq!(display.layout.wrapper.pager, Some(PagerKind::LoadMore));
        assert_eq!(display.layout.offset, 2);
        let again: QueryDisplay =
            serde_json::from_value(serde_json::to_value(&display).unwrap()).unwrap();
        assert_eq!(again.layout, display.layout);
    }

    #[test]
    fn a_display_without_the_new_keys_writes_none_of_them() {
        let display: QueryDisplay =
            serde_json::from_value(serde_json::json!({"format": "table"})).unwrap();
        let json = serde_json::to_value(&display).unwrap();
        for key in ["spread", "row", "wrapper", "exposed_sorts", "offset"] {
            assert!(json.get(key).is_none(), "{key} written: {json}");
        }
    }

    #[test]
    fn the_infinite_pager_style_reads_as_load_more() {
        let config: PagerConfig =
            serde_json::from_value(serde_json::json!({"enabled": true, "style": "infinite"}))
                .unwrap();
        assert_eq!(PagerKind::from_config(&config), PagerKind::LoadMore);
    }

    /// A display written by a later release, with keys and values this one
    /// does not know, still reads: unknown keys are ignored and unknown
    /// values fall back to their defaults, so a rollback never loses a
    /// gather.
    #[test]
    fn a_later_releases_display_parts_still_read() {
        let display: QueryDisplay = serde_json::from_value(serde_json::json!({
            "format": "list",
            "spread": { "name": "carousel", "settings": { "loop": true }, "later": 1 },
            "row": { "lens": "card", "later_key": 1 },
            "wrapper": {
                "pager": "infinite_scroll",
                "live_summary": true,
                "grouping": [{ "field": "created", "transform": "week", "order": "newest" }]
            },
            "exposed_sorts": [{ "field": "title", "label": "Title", "directions": ["sideways"] }],
            "offset": "three"
        }))
        .unwrap();
        let layout = &display.layout;
        assert_eq!(layout.spread.as_ref().unwrap().name, "carousel");
        assert_eq!(layout.row.as_ref().unwrap().lens.as_deref(), Some("card"));
        assert_eq!(layout.wrapper.pager, None);
        assert_eq!(layout.wrapper.grouping[0].transform, GroupTransform::None);
        assert_eq!(layout.wrapper.grouping[0].order, GroupOrder::Rows);
        assert!(layout.exposed_sorts[0].directions.is_empty());
        assert_eq!(layout.offset, 0);
    }

    #[test]
    fn a_display_read_to_save_refuses_what_it_cannot_read() {
        for bad in [
            serde_json::json!({ "format": "list", "offset": "three" }),
            serde_json::json!({ "format": "list", "spread": { "settings": {} } }),
            serde_json::json!({ "format": "list", "wrapper": { "pager": "sideways" } }),
        ] {
            let error = QueryDisplay::from_value_strict(bad.clone()).unwrap_err();
            assert!(!error.to_string().is_empty(), "{bad}");
            // Read as stored, the same display still reads.
            serde_json::from_value::<QueryDisplay>(bad).unwrap();
        }
        let good = QueryDisplay::from_value_strict(serde_json::json!({
            "format": "list",
            "offset": 2,
            "spread": { "name": "grid" },
        }))
        .unwrap();
        assert_eq!(good.layout.offset, 2);
        // Strictness ends with the read.
        let after: QueryDisplay =
            serde_json::from_value(serde_json::json!({ "format": "list", "offset": "three" }))
                .unwrap();
        assert_eq!(after.layout.offset, 0);
    }

    fn feed_of(feed: serde_json::Value) -> GatherFeed {
        serde_json::from_value(feed).unwrap()
    }

    /// B664: a feed that does not say otherwise carries the full text,
    /// including every feed saved before the setting was always written.
    #[test]
    fn a_feed_without_the_setting_carries_the_full_text() {
        assert!(feed_of(serde_json::json!({ "path": "/rss/a.xml" })).full_content);
        assert!(
            feed_of(serde_json::json!({ "path": "/rss/a.xml", "full_content": true })).full_content
        );
        assert!(
            !feed_of(serde_json::json!({ "path": "/rss/a.xml", "full_content": false }))
                .full_content
        );
    }

    /// B664: the choice is always written, so a feed whose owner chose the
    /// summary keeps it through a save and a read.
    #[test]
    fn a_feeds_choice_is_always_written() {
        for full in [true, false] {
            let feed = feed_of(serde_json::json!({ "path": "/rss/a.xml", "full_content": full }));
            let written = serde_json::to_value(&feed).unwrap();
            assert_eq!(
                written["full_content"],
                serde_json::json!(full),
                "{written}"
            );
            assert_eq!(feed_of(written).full_content, full);
        }
        let display: QueryDisplay = serde_json::from_value(serde_json::json!({
            "feed": { "path": "/rss/a.xml", "full_content": false }
        }))
        .unwrap();
        let yaml = serde_yml::to_string(&display).unwrap();
        assert!(yaml.contains("full_content: false"), "{yaml}");
        let back: QueryDisplay = serde_yml::from_str(&yaml).unwrap();
        assert!(!back.feed.unwrap().full_content);
    }
}
