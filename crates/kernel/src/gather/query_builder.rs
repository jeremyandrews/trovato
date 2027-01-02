//! Gather query builder using SeaQuery.
//!
//! Generates type-safe SQL queries from QueryDefinition with support for:
//! - JSONB field extraction
//! - Category hierarchy filters
//! - Stage-aware queries
//! - Pagination

use super::access::ACCESS_COLUMNS;
use super::extension::{FilterContext, GatherExtensionRegistry};
use super::field_sql::{self, FieldKind};
use super::handlers::is_safe_identifier;
use super::joinable::sql_false;
use super::types::{
    AggregateFunction, Conjunction, FilterGroup, FilterOperator, FilterValue, JoinType, NullsOrder,
    QueryAggregate, QueryDefinition, QueryFilter, QueryRelationship, RelationshipMode,
    SortDirection,
};
use crate::content::translation::{self, Parts};
use crate::tap::UserContext;
use sea_query::{
    Alias, Asterisk, Cond, Expr, ExprTrait, Func, Iden, IntoIden, IntoTableRef, Order,
    PostgresQueryBuilder, Query, SelectStatement, SimpleExpr, TableRef,
    extension::postgres::PgExpr,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// Identifier for dynamic table/column names.
#[allow(dead_code)]
#[derive(Iden)]
#[iden = "item"]
struct ItemTable;

/// The fewest equalities on served text fields worth asking a type's GIN
/// over the whole copy column for at once (B207). Measured at a million
/// items: three or more narrow the rows far below what any one field's
/// B-tree reaches (five fields ANDed: 60 ms on B-trees, 15 ms with the
/// GIN), while for two the planner, which underrates containment, takes the
/// GIN even where a B-tree walk in date order is twenty times faster.
pub(crate) const CONTAINMENT_MIN_EQUALITIES: usize = 3;

/// The deepest window (`offset + limit`) a keyed page reads: each key's probe
/// returns that many rows, so a deeper page falls back to `EXISTS`.
pub(crate) const KEYED_PAGE_MAX: u64 = 1000;

/// The alias of the keys subquery in a keyed page; a name no base table takes.
const KEYS_ALIAS: &str = "gather_keys";

/// The columns of an item everybody who may open it is shown: a listing chosen or
/// ordered by one of these tells nothing of a field.
pub(crate) const PLAIN_ITEM_COLUMNS: [&str; 21] = [
    "id",
    "type",
    "kind",
    "title",
    "author_id",
    "status",
    "created",
    "changed",
    "promote",
    "sticky",
    "stage_id",
    "language",
    "tenant_id",
    "host_id",
    "item_group_id",
    "category_id",
    "current_revision_id",
    "retention_days",
    "comment_mode",
    COMMENT_COUNT,
    LAST_ACTIVITY,
];

/// An item's number of comments a visitor sees: a column of every item gather
/// that `item` does not have ([`GatherQueryBuilder::column_expr`]).
const COMMENT_COUNT: &str = "comment_count";

/// When an item was last changed or, if later, when the newest comment a
/// visitor sees was made: another column of every item gather, computed for a
/// gather that names it. `item.*` does not bring it.
const LAST_ACTIVITY: &str = "last_activity";

/// What of the base item, beside [`PLAIN_ITEM_COLUMNS`], chooses or orders the rows of
/// a gather ([`GatherQueryBuilder::steered_by`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SteeredBy {
    /// These fields, each by its name: none, for a gather by plain columns.
    Fields(std::collections::BTreeSet<String>),
    /// Something that may hold what any field does: a search, a ranking, a column made
    /// of the fields, a plugin's own operator.
    Anything,
}

/// The profiles that a gather steered by a field leaves out, whatever its visibility
/// opens, because a limit or a plugin refuses one to the viewer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Withheld {
    /// None: the visibility alone decides.
    #[default]
    Nobodys,
    /// All but the viewer's own: what steers the gather may be any field, the refused one
    /// among them.
    Others,
    /// All of them: the refused field itself steers it, or a plugin that guards fields is
    /// missing or does not answer.
    Everybodys,
}

/// Query builder for Gather queries.
pub struct GatherQueryBuilder {
    definition: QueryDefinition,
    stage_ids: Vec<Uuid>,
    extensions: Option<Arc<GatherExtensionRegistry>>,
    /// Optional language code for translation overlay.
    ///
    /// When set, the builder LEFT JOINs the published translations and COALESCEs
    /// `title` and `fields` so translated content is returned when available.
    language: Option<String>,
    /// The fields a translation does not hold whole, by item type
    /// ([`Parts`]): read from the original in every language.
    parts: std::collections::BTreeMap<String, Parts>,
    /// Optional tenant ID for multi-tenant filtering.
    ///
    /// When set, adds `WHERE tenant_id = $id` to all queries.
    /// `None` means no tenant filtering (backward compatible).
    tenant_id: Option<Uuid>,
    /// The tenant whose rows a join onto a per site table may reach
    /// (hosted tenancy part 2). Set by [`Self::with_tenant`], and on its own
    /// by [`Self::with_join_tenant`] for a gather whose base table is shared:
    /// a shared base row must not lead to another site's tag or item.
    join_tenant_id: Option<Uuid>,
    /// The viewer whose SQL-expressible access is pushed into the query as a
    /// mandatory predicate (Story 3.4). `None` disables the SQL predicate
    /// (item-access is then enforced entirely by the post-fetch pass); a viewer
    /// scopes the DB scan cheaply. See [`Self::add_access_predicate`].
    viewer: Option<UserContext>,
    /// For a lightweight-record gather (P11g / D-55): the record type's declared
    /// published-flag column, if any. When set and the viewer is not an admin,
    /// the builder restricts results to published rows (`<col> = true`) — the
    /// record-level visibility tier. `None` for Item gathers (which have no
    /// record published column) and for always-published record types, leaving
    /// the emitted Item SQL untouched.
    record_published_column: Option<String>,
    /// How each field of the definition's item type is read in SQL
    /// ([`FieldKind`]), by field name. A field missing here is read as text,
    /// or as a number when it is compared with one.
    field_kinds: HashMap<String, FieldKind>,
    /// The fields of the item type whose copy in `item.filter_values` and
    /// index are ready ([`field_sql::read`]); every other field is read
    /// from `item.fields`.
    served: HashSet<String>,
    /// Whether the item type's GIN over the whole copy is ready, so several
    /// equalities can be asked of it at once.
    type_gin: bool,
    /// The group access predicate for the viewer (B298a), built by
    /// [`crate::group::GroupRules::predicate`]: grouped rows the viewer may
    /// not see are never fetched. `None` when no group type governs the
    /// queried item types, which leaves the emitted SQL as it was.
    group_predicate: Option<crate::group::GroupPredicate>,
    /// The item fields `tap_item_access` plugins declared, per type (B411):
    /// projected as `super::access::ACCESS_FIELDS_COLUMN` so the access
    /// pass can send them. Empty leaves the emitted SQL as it was.
    access_fields: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,

    /// The viewer's site rule, when the predicate must be exact
    /// ([`Self::with_site_rule`]).
    site_rule: Option<crate::access::sql::SiteRule>,

    /// The fields of somebody else's profile the viewer is shown
    /// ([`Self::with_shown_profile_fields`]).
    shown_profile_fields: std::collections::HashSet<String>,
    /// Which profiles are left out of a gather steered by a field of one, whatever its
    /// visibility ([`Self::with_profiles_withheld`]).
    profiles_withheld: Withheld,

    /// The fields the viewer may not see, by comment type
    /// ([`Self::with_hidden_comment_fields`]).
    hidden_comment_fields: std::collections::BTreeMap<String, Vec<String>>,

    /// Those of them no row is chosen by ([`Self::with_hidden_comment_fields`]).
    unchosen_comment_fields: std::collections::BTreeMap<String, Vec<String>>,

    /// The fields each comment type adds, by its name
    /// ([`Self::with_added_comment_fields`]).
    added_comment_fields: std::collections::BTreeMap<String, Vec<String>>,
    /// The `Link` fields of comments and profiles ([`Self::with_item_link_fields`]).
    item_link_fields: super::item_links::ItemLinkFields,
    /// What a full text filter asks for, by its value, and what it may read of the
    /// comments ([`Self::with_searches`]).
    searches: HashMap<String, Vec<crate::search::entries::Asked>>,
    comments_read: crate::search::CommentsRead,
}

impl GatherQueryBuilder {
    /// The definition this builder reads.
    pub(crate) fn definition(&self) -> &QueryDefinition {
        &self.definition
    }

    /// Create a new query builder targeting a single stage.
    pub fn new(definition: QueryDefinition, stage_id: Uuid) -> Self {
        Self {
            definition,
            stage_ids: vec![stage_id],
            extensions: None,
            language: None,
            parts: std::collections::BTreeMap::new(),
            tenant_id: None,
            join_tenant_id: None,
            viewer: None,
            record_published_column: None,
            field_kinds: HashMap::new(),
            served: HashSet::new(),
            type_gin: false,
            group_predicate: None,
            access_fields: std::collections::BTreeMap::new(),
            site_rule: None,
            shown_profile_fields: Default::default(),
            profiles_withheld: Withheld::default(),
            hidden_comment_fields: Default::default(),
            unchosen_comment_fields: Default::default(),
            added_comment_fields: Default::default(),
            item_link_fields: Default::default(),
            searches: Default::default(),
            comments_read: Default::default(),
        }
    }

    /// Create a query builder with stage overlay (hierarchy).
    ///
    /// When multiple stages are provided, the query will match items in
    /// ANY of those stages, enabling content overlay across stages.
    pub fn new_with_stages(definition: QueryDefinition, stage_ids: Vec<Uuid>) -> Self {
        Self {
            definition,
            stage_ids,
            extensions: None,
            language: None,
            parts: std::collections::BTreeMap::new(),
            tenant_id: None,
            join_tenant_id: None,
            viewer: None,
            record_published_column: None,
            field_kinds: HashMap::new(),
            served: HashSet::new(),
            type_gin: false,
            group_predicate: None,
            access_fields: std::collections::BTreeMap::new(),
            site_rule: None,
            shown_profile_fields: Default::default(),
            profiles_withheld: Withheld::default(),
            hidden_comment_fields: Default::default(),
            unchosen_comment_fields: Default::default(),
            added_comment_fields: Default::default(),
            item_link_fields: Default::default(),
            searches: Default::default(),
            comments_read: Default::default(),
        }
    }

    /// Name the fields the viewer may not see, by comment type: a comment of
    /// such a type is not listed where the gather chooses its rows by one of
    /// them, and not reached through a relationship the gather reads one by.
    /// The fields of a joined row are not decided one by one, as a base row's
    /// are, so what is in them, and which rows a filter on them finds, is not
    /// told at all.
    ///
    /// `unchosen` are those of them that choose no row either: all, but for a comment's
    /// own fields while everything is hidden because a plugin that guards fields fails or
    /// is missing. No filter or order of the reader's is left then, and what the gather's
    /// maker chose by them lists as it does without a guard.
    pub(crate) fn with_hidden_comment_fields(
        mut self,
        fields: std::collections::BTreeMap<String, Vec<String>>,
        unchosen: std::collections::BTreeMap<String, Vec<String>>,
    ) -> Self {
        self.hidden_comment_fields = fields;
        self.unchosen_comment_fields = unchosen;
        self
    }

    /// Name the fields each comment type adds. A comment that holds a value under
    /// another name reads as one that holds none: its field was deleted, and the
    /// rules on who may see it with it ([`Self::undeclared`]).
    pub(crate) fn with_added_comment_fields(
        mut self,
        fields: std::collections::BTreeMap<String, Vec<String>>,
    ) -> Self {
        self.added_comment_fields = fields;
        self
    }

    /// Name the `Link` fields of comments and of profiles: wherever a statement reads
    /// one, a row that holds a link to an item in it reads as one that holds none
    /// ([`super::item_links`]).
    pub(crate) fn with_item_link_fields(
        mut self,
        fields: super::item_links::ItemLinkFields,
    ) -> Self {
        self.item_link_fields = fields;
        self
    }

    /// What the full text filters over `item` ask for, by the text of each
    /// ([`super::full_text_query`]), in searches that all have to find the item, and what
    /// they may read of the comments on an item. A filter whose text is not among them
    /// reads the items' own words alone.
    pub(crate) fn with_searches(
        mut self,
        searches: HashMap<String, Vec<crate::search::entries::Asked>>,
        comments: crate::search::CommentsRead,
    ) -> Self {
        self.searches = searches;
        self.comments_read = comments;
        self
    }

    /// Set the lightweight-record published-flag column (P11g / D-55).
    ///
    /// Applied by the access-predicate pass as the record-level visibility tier:
    /// non-admin viewers see only published rows. Pass `None` for an
    /// always-published record type (no predicate).
    pub fn with_record_published(mut self, column: Option<String>) -> Self {
        self.record_published_column = column;
        self
    }

    /// The table the definition reads.
    pub(super) fn base_table(&self) -> &str {
        &self.definition.base_table
    }

    /// Whether the definition lists every site's rows on the network host.
    pub(super) fn network_wide(&self) -> bool {
        self.definition.network_wide
    }

    /// Set the tenant ID for multi-tenant query filtering.
    pub fn with_tenant(mut self, tenant_id: Uuid) -> Self {
        self.tenant_id = Some(tenant_id);
        self.join_tenant_id = Some(tenant_id);
        self
    }

    /// Restrict joins onto per site tables to `tenant_id`'s rows (and the
    /// workflow stages, which every site sees) without filtering the base table.
    pub fn with_join_tenant(mut self, tenant_id: Uuid) -> Self {
        self.join_tenant_id = Some(tenant_id);
        self
    }

    /// Set the viewer whose SQL-expressible access is pushed into the query as a
    /// mandatory predicate (Story 3.4). Applied by `build`/`build_count`.
    pub fn with_viewer(mut self, viewer: Option<UserContext>) -> Self {
        self.viewer = viewer;
        self
    }

    /// Set the item fields `tap_item_access` plugins declared (B411), so each
    /// item row carries them, read from the same expression the row shows,
    /// in the access fields column the gather's access pass reads.
    pub fn with_access_fields(
        mut self,
        declared: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    ) -> Self {
        self.access_fields = declared;
        self
    }

    /// Set the site rule ([`crate::access::sql::site_rule_sql`]) that makes
    /// an item gather's access predicate exact, for a page read without the
    /// access scan (B507).
    pub(crate) fn with_site_rule(mut self, rule: Option<crate::access::sql::SiteRule>) -> Self {
        self.site_rule = rule;
        self
    }

    /// Set the fields the viewer is shown in a profile of the request's site that is not
    /// their own (`ItemService::shown_profile_fields`), for a gather that lists profiles
    /// and is steered by a field ([`Self::reads_a_profiles_fields`]). Without it such a
    /// gather lists nobody else's.
    pub(crate) fn with_shown_profile_fields(
        mut self,
        shown: std::collections::HashSet<String>,
    ) -> Self {
        self.shown_profile_fields = shown;
        self
    }

    /// Say which profiles the gather does not list, as the viewer is refused one of the
    /// fields that steer it (`ItemService::refused_profile_fields`).
    pub(crate) fn with_profiles_withheld(mut self, withheld: Withheld) -> Self {
        self.profiles_withheld = withheld;
        self
    }

    /// Whether item rows carry `super::access::ACCESS_FIELDS_COLUMN`.
    pub(crate) fn projects_access_fields(&self) -> bool {
        self.is_item_table()
            && !self.definition.aggregation.is_grouped()
            && !self.access_fields.is_empty()
    }

    /// Set the group access predicate (B298a), applied with the other
    /// mandatory access predicates of an item gather.
    pub fn with_group_predicate(mut self, predicate: Option<crate::group::GroupPredicate>) -> Self {
        self.group_predicate = predicate;
        self
    }

    /// Set how each field of the item type is read ([`FieldKind`]), so a
    /// filter or sort on it emits the expression its index covers.
    pub fn with_field_kinds(mut self, kinds: HashMap<String, FieldKind>) -> Self {
        self.field_kinds = kinds;
        self
    }

    /// Set which fields are served from the copy column and its indexes,
    /// and whether the type's GIN over the whole copy is ready.
    pub fn with_served(mut self, served: HashSet<String>, type_gin: bool) -> Self {
        self.served = served;
        self.type_gin = type_gin;
        self
    }

    /// Set the extension registry for custom filter/sort/relationship handling.
    pub fn with_extensions(mut self, extensions: Arc<GatherExtensionRegistry>) -> Self {
        self.extensions = Some(extensions);
        self
    }

    /// Set the language for translation overlay.
    ///
    /// When set, the query will LEFT JOIN the published translations on the base
    /// table's `id` column and COALESCE `title` and `fields` from the
    /// translation row, falling back to the original item values.
    pub fn with_language(mut self, language: Option<String>) -> Self {
        self.language = language;
        self
    }

    /// Set what a translation does not hold whole, by item type.
    pub(crate) fn with_translated_parts(
        mut self,
        parts: std::collections::BTreeMap<String, Parts>,
    ) -> Self {
        self.parts = parts;
        self
    }

    /// Build the main SELECT query for the given 1-indexed `page` of `per_page`.
    pub fn build(&self, page: u32, per_page: u32) -> String {
        let offset = (page.saturating_sub(1) as u64) * per_page as u64;
        self.build_window(offset, per_page as u64)
    }

    /// Build the main SELECT query for an explicit `(offset, limit)` window.
    ///
    /// The over-fetch/backfill loop (Story 3.4) calls this directly with growing
    /// windows over the same rank order, rather than page-at-a-time.
    pub fn build_window(&self, offset: u64, limit: u64) -> String {
        if let Some(rel) = self.keyed_exists(offset, limit) {
            return self.build_keyed_window(rel, offset, limit);
        }
        let mut query = self.build_select();

        // ORDER BY
        self.add_sorts(&mut query);

        // LIMIT/OFFSET for the requested window
        query.limit(limit);
        query.offset(offset);

        let mut sql = query.to_string(PostgresQueryBuilder);

        // Post-process: replace placeholders with COALESCE expressions for
        // translated title and fields when a translation JOIN is active, and
        // for a stage's pending revisions when a stage is read (B441).
        if (self.language.is_some() || self.pending_stage().is_some()) && self.is_item_table() {
            sql = self.apply_translation_coalesce(sql);
        }

        sql
    }

    /// A keyset window of the base table's rows: those whose id is greater than
    /// `after`, in id order, at most `limit` of them. Never an `OFFSET`.
    ///
    /// Cut from the same SELECT as [`Self::build_window`] (projection, joins,
    /// filters, tenant, access predicate, stage), so it reads the same rows; the
    /// definition's own sorts are not used, the order is the base table's id.
    /// A background export reads a gather in these windows, each starting where
    /// the last id of the one before ended, so a read costs the same at the
    /// millionth row as at the first.
    pub fn build_keyset_window(&self, after: Option<Uuid>, limit: u64) -> String {
        let id = (Alias::new(&self.definition.base_table), Alias::new("id"));
        let mut query = self.build_select();
        if let Some(after) = after {
            query.and_where(Expr::col(id.clone()).gt(after));
        }
        query.order_by(id, Order::Asc);
        query.limit(limit);

        let mut sql = query.to_string(PostgresQueryBuilder);
        // The same post-processing a page gets: the translation and pending
        // revision overlays.
        if (self.language.is_some() || self.pending_stage().is_some()) && self.is_item_table() {
            sql = self.apply_translation_coalesce(sql);
        }
        sql
    }

    /// The SELECT of one row of a tag page read by cursor (BG11 part 7):
    /// the projection and every predicate, narrowed to the item the outer
    /// statement's `k.item_id` names. No order, no limit.
    pub(crate) fn build_for_keyed_item(&self) -> String {
        let mut query = self.build_select();
        query.and_where(Expr::cust(format!(
            "{}.id = k.item_id",
            self.definition.base_table
        )));
        let mut sql = query.to_string(PostgresQueryBuilder);
        if (self.language.is_some() || self.pending_stage().is_some()) && self.is_item_table() {
            sql = self.apply_translation_coalesce(sql);
        }
        sql
    }

    /// The base table to select from.
    fn base(&self) -> TableRef {
        self.table(&self.definition.base_table)
    }

    /// The table `name` to read rows of: for the item types, those the site
    /// reads ([`crate::models::item_type`]), which no plain read of the table
    /// answers.
    ///
    /// For the audit log, off a site's own host, each row with who acted: what
    /// `audit_network_actor` keeps of a network administrator's row on a site
    /// takes the place of what the row leaves out, as on the operator's report. A
    /// site's host reads the table alone.
    fn table(&self, name: &str) -> TableRef {
        let site = self
            .join_tenant_id
            .unwrap_or_else(crate::tenant_scope::write_tenant);
        if name == "audit_log"
            && site == crate::models::tenant::DEFAULT_TENANT_ID
            && !crate::tenant_scope::on_site_host()
        {
            let of = |table: &str, column: &str| Expr::col((Alias::new(table), Alias::new(column)));
            let mut rows = Query::select();
            for column in [
                "id",
                "action",
                "entity_type",
                "created",
                "tenant_id",
                "by_network",
            ] {
                rows.expr_as(of("r", column), Alias::new(column));
            }
            for column in ["entity_id", "user_id", "ip_address", "details"] {
                let known = Func::coalesce([of("n", column).into(), of("r", column).into()]);
                rows.expr_as(known, Alias::new(column));
            }
            rows.from_as(Alias::new(name), Alias::new("r")).join_as(
                sea_query::JoinType::LeftJoin,
                Alias::new("audit_network_actor"),
                Alias::new("n"),
                of("n", "row_id").equals((Alias::new("r"), Alias::new("id"))),
            );
            return TableRef::SubQuery(rows, Alias::new(name).into_iden());
        }
        if name != "item_type" {
            return Alias::new(name).into_table_ref();
        }
        TableRef::FunctionCall(
            Func::cust(Alias::new("item_types_of")).arg(site),
            Alias::new(name).into_iden(),
        )
    }

    /// The SELECT every window is cut from: projection, joins, every
    /// predicate, and any grouping. No order, no limit.
    fn build_select(&self) -> SelectStatement {
        self.build_select_skipping(None)
    }

    /// [`Self::build_select`] without the unreferenced `exists` relationship
    /// `skip` (a keyed page replaces it).
    fn build_select_skipping(&self, skip: Option<&str>) -> SelectStatement {
        let mut query = Query::select();

        // SELECT fields
        self.add_select_fields(&mut query);

        // FROM base table
        query.from(self.base());

        // Translation overlay: LEFT JOIN the translations when language is set
        self.add_translation_join(&mut query);

        // A stage's pending revisions (B441): one LEFT JOIN when a stage is
        // read, none on Live.
        self.add_pending_join(&mut query);

        // JOINs
        self.add_joins(&mut query);

        // WHERE conditions
        self.add_filters(&mut query);

        // Filter by tenant (multi-tenancy — injected automatically), ahead of
        // the access predicate: the site is the wall, group rules only
        // narrow what it admits (hosted tenancy part 7).
        self.add_tenant_filter(&mut query);

        // Mandatory item-access predicate (Story 3.4, SQL-expressible tier)
        self.add_access_predicate(&mut query);

        // Filter by stage (only for stage-aware tables like `item`)
        self.add_stage_filter(&mut query);
        self.add_kind_filter(&mut query);

        // Filter by item_type if specified
        if let Some(ref item_type) = self.definition.item_type {
            query.and_where(
                Expr::col((Alias::new(&self.definition.base_table), Alias::new("type")))
                    .eq(item_type),
            );
        }

        self.add_unreferenced_exists(&mut query, skip);

        // GROUP BY / HAVING / DISTINCT
        self.add_aggregation(&mut query);

        query
    }

    /// Build a COUNT query for total results.
    ///
    /// A grouped or distinct definition counts its result rows, the groups,
    /// by counting the SELECT they come from.
    pub fn build_count(&self) -> String {
        if self.definition.aggregation.is_set() {
            let inner = self.build_select().to_string(PostgresQueryBuilder);
            return format!("SELECT COUNT(*) FROM ({inner}) AS \"_g\"");
        }
        let mut query = Query::select();

        // SELECT COUNT(*)
        query.expr(Expr::col(Asterisk).count());

        // FROM base table
        query.from(self.base());

        // Translation overlay does not affect COUNT — the JOIN does not
        // change the number of rows (it's a LEFT JOIN matched on item_id
        // + language, which is at most one row per item).

        // JOINs
        self.add_joins(&mut query);

        // WHERE conditions
        self.add_filters(&mut query);

        // Tenant filter (multi-tenancy), ahead of the access predicate.
        self.add_tenant_filter(&mut query);

        // Mandatory item-access predicate (Story 3.4, SQL-expressible tier)
        self.add_access_predicate(&mut query);

        // Stage filter (only for stage-aware tables)
        self.add_stage_filter(&mut query);
        self.add_kind_filter(&mut query);

        // Item type filter
        if let Some(ref item_type) = self.definition.item_type {
            query.and_where(
                Expr::col((Alias::new(&self.definition.base_table), Alias::new("type")))
                    .eq(item_type),
            );
        }

        self.add_unreferenced_exists(&mut query, None);

        query.to_string(PostgresQueryBuilder)
    }

    /// `base.tenant_id = <site>` when the query is scoped to a site.
    fn add_tenant_filter(&self, query: &mut SelectStatement) {
        if let Some(tid) = self.tenant_id {
            query.and_where(
                Expr::col((
                    Alias::new(&self.definition.base_table),
                    Alias::new("tenant_id"),
                ))
                .eq(tid),
            );
        }
    }

    /// Push the SQL-expressible slice of item access into the query as a
    /// mandatory predicate (Story 3.4, design §1 tier a).
    ///
    /// With a site rule ([`Self::with_site_rule`]) it is exact. Otherwise it
    /// is a **sound superset** filter: it only ever excludes rows the
    /// authoritative post-fetch `check_access` pass would also deny, so it can
    /// never hide an item the viewer may see. The residual (plugin
    /// `tap_item_access` votes, and the authenticated role tier) is enforced by
    /// that post-fetch pass — this predicate only cheaply narrows the candidate
    /// scan so the over-fetch loop is not scanning the corpus.
    ///
    /// Scope (deliberately conservative): the predicate is applied only for
    /// an **anonymous** viewer whose role permissions grant nothing beyond
    /// the published fast path (the standard anonymous role), as `status =
    /// 1`. Whether they do is read from the item rule's own table of role
    /// grants ([`crate::access::sql::roles_may_grant`]), so a type grant
    /// under its older name (`view article content`) counts as much as
    /// `view any article` (B401). For authenticated viewers their item
    /// access is enforced entirely by the post-fetch pass (bounded by the
    /// over-fetch scan cap). A plugin's Grant on an unpublished item to such
    /// an anonymous visitor is not seen here: a listing leaves it out.
    /// [`Self::scan_reads_published_only`] is the test, and the choice of the
    /// page path ([`super::access::PagePath::choose`]) reads the same one.
    fn add_access_predicate(&self, query: &mut SelectStatement) {
        if self.is_item_table() {
            // The whole rule: a governed row by its groups alone, any other
            // by the site rule, as `check_access` splits them.
            // Groups govern content alone: a content row is decided with
            // them by the content part of the rule, a media row by the media
            // part alone (the group predicate admits no media row), and a menu
            // link by its own part, in a gather that lists them.
            let lists = super::access::ListedKinds::of(&self.definition);
            if let Some(rule) = &self.site_rule {
                let admitted = match &self.group_predicate {
                    None => rule.as_sql().to_string(),
                    Some(groups) => {
                        let content = if rule.is_published_only() {
                            groups.with_site_rule(rule.content_sql())
                        } else {
                            groups.deciding_governed_rows(rule.content_sql())
                        };
                        // A tile row by the tile part alone, as a media row.
                        let others: Vec<&str> = rule
                            .media_sql()
                            .into_iter()
                            .chain(rule.tile_sql())
                            .collect();
                        if others.is_empty() {
                            content
                        } else {
                            format!("({content} OR {})", others.join(" OR "))
                        }
                    }
                };
                // Menu links and profiles by theirs, where the gather asks for them.
                let links = rule.link_sql().filter(|_| lists.links);
                let profiles = rule.profile_sql().filter(|_| lists.profiles);
                let admitted = [links, profiles]
                    .into_iter()
                    .flatten()
                    .fold(admitted, |rule, (part, _)| format!("({rule} OR {part})"));
                query.and_where(Expr::cust(admitted));
                return;
            }
            // A media row is decided by the media rule alone, which no group
            // and no status reaches (an unpublished media item a published
            // post uses is visible): the narrowing below is for content rows,
            // and a media row is left to the post fetch `check_access` pass, as
            // a menu link, a profile, a comment and a translation are.
            let content_only = |expr: SimpleExpr| {
                let others = [
                    (
                        lists.media,
                        crate::content::kind::media_predicate_qualified(),
                    ),
                    (
                        lists.links,
                        crate::content::kind::menu_link_predicate_qualified(),
                    ),
                    (
                        lists.profiles,
                        crate::content::kind::profile_predicate_qualified(),
                    ),
                    (
                        lists.translations,
                        crate::content::kind::translation_predicate_qualified(),
                    ),
                    (
                        lists.comments,
                        crate::content::kind::comment_predicate_qualified(),
                    ),
                ];
                others
                    .into_iter()
                    .filter(|(listed, _)| *listed)
                    .fold(expr, |expr, (_, kind)| Expr::cust(kind).or(expr))
            };
            // Group rules (B298a): exact, not a superset. The post fetch
            // `check_access` pass applies the same rule source again.
            if let Some(predicate) = &self.group_predicate {
                query.and_where(content_only(predicate.expr()));
            }
            if self.scan_reads_published_only() {
                query.and_where(content_only(
                    Expr::col((
                        Alias::new(&self.definition.base_table),
                        Alias::new("status"),
                    ))
                    .eq(1i16),
                ));
            }
            return;
        }

        // Lightweight-record record-level visibility (P11g / D-55): a record type
        // with a declared published-flag column is visible to non-admins only
        // when published. Records have no per-row access tap in 1.0 (that would be
        // a second access path), so this boolean predicate is the *exact*
        // record-level filter — admin sees all, everyone else sees published rows.
        // Field-level visibility is refined post-fetch through the same FR-8 seam
        // Items use. An always-published record type declares no column, so no
        // predicate is emitted.
        if let Some(published_col) = &self.record_published_column {
            // A site's own administrator sees every row of the site's: of a
            // table that is not per site, only what everyone sees.
            let sees_all = self.viewer.as_ref().is_some_and(|viewer| {
                viewer.is_network_admin() || (viewer.is_admin() && self.tenant_id.is_some())
            });
            if !sees_all {
                query.and_where(
                    Expr::col((
                        Alias::new(&self.definition.base_table),
                        Alias::new(published_col),
                    ))
                    .eq(true),
                );
            }
        }
    }

    /// Whether the access scan of this item gather reads published content
    /// alone: the viewer is anonymous, and neither their role permissions nor
    /// a group role can open an unpublished item to them.
    ///
    /// The one test of it. [`Self::add_access_predicate`] narrows the scan by
    /// it, and [`super::access::PagePath::choose`] lets a site's voting
    /// plugins be skipped only when it holds: no draft is then a candidate,
    /// so no plugin's vote on one can show or hide a row.
    ///
    /// Only for an anonymous viewer with no unpublished granting permission:
    /// the case that is provably sound without replicating the role
    /// permission logic in SQL. A group role can grant an anonymous viewer
    /// unpublished items too (B298a); the group predicate says whether one
    /// does. A gather with no viewer set is not narrowed.
    pub(crate) fn scan_reads_published_only(&self) -> bool {
        let Some(viewer) = &self.viewer else {
            return false;
        };
        !viewer.is_admin()
            && !viewer.authenticated
            && !crate::access::sql::roles_may_grant(&crate::access::ViewerFacts::of(viewer), "view")
            && !self
                .group_predicate
                .as_ref()
                .is_some_and(crate::group::GroupPredicate::may_allow_unpublished)
    }

    /// Add stage_id filter to the query if the definition is stage-aware.
    ///
    /// Uses `= $val` for a single stage, `IN (...)` for hierarchy overlay.
    /// UUIDs are passed directly to SeaQuery (via `with-uuid` feature).
    fn add_stage_filter(&self, query: &mut SelectStatement) {
        if !self.definition.stage_aware {
            return;
        }
        let col = Expr::col((
            Alias::new(&self.definition.base_table),
            Alias::new("stage_id"),
        ));
        if self.stage_ids.len() == 1 {
            query.and_where(col.eq(self.stage_ids[0]));
        } else {
            query.and_where(col.is_in(self.stage_ids.clone()));
        }
    }

    /// The kind predicate of an item gather: content only, or the gather's
    /// own `kinds`. Literal SQL, never bound, so a generic plan can still
    /// prove a partial index on `kind`. Only kind names of a safe shape reach the text, never
    /// anything else. A gather over another table ignores it.
    fn add_kind_filter(&self, query: &mut SelectStatement) {
        if !self.is_item_table() {
            return;
        }
        query.and_where(Expr::cust(crate::content::kind::kinds_predicate(
            &self.definition.kinds,
        )));
        self.add_comment_field_rule(query);
        self.add_profile_field_rule(query);
    }

    /// Leave out the profiles of which the viewer is not shown a field the gather
    /// chooses or orders its rows by, and the translations of them, when it lists
    /// either: which rows match, their order and their number would tell what the
    /// field holds. Every other row is filtered as before.
    fn add_profile_field_rule(&self, query: &mut SelectStatement) {
        use crate::content::profile_kind::{
            shown_fields, shown_open_fields, shows_every_profile_to,
        };
        let lists = super::access::ListedKinds::of(&self.definition);
        if !(lists.profiles || lists.translations) {
            return;
        }
        let every_site = self.definition.network_wide;
        let viewer = self.viewer.as_ref();
        // Every field of a profile of the request's site is open to them.
        let all_here = viewer.is_some_and(|v| shows_every_profile_to(v, false));
        let rule = match self.steered_by() {
            SteeredBy::Fields(names) if names.is_empty() => None,
            // Nobody's own is among them.
            _ if self.profiles_withheld == Withheld::Everybodys => shown_fields(None, every_site),
            _ if self.profiles_withheld == Withheld::Others => {
                let only = viewer.map(|v| UserContext::authenticated(v.id, Vec::new()));
                shown_fields(only.as_ref(), every_site)
            }
            _ if all_here => shown_open_fields(viewer, every_site),
            SteeredBy::Fields(names)
                if names.iter().all(|n| self.shown_profile_fields.contains(n)) =>
            {
                shown_open_fields(viewer, every_site)
            }
            _ => shown_fields(viewer, every_site),
        };
        if let Some(rule) = rule {
            query.and_where(rule);
        }
    }

    /// What the gather chooses or orders its rows by, when it lists profiles or
    /// translations and that is a field: which fields the viewer is shown then matters to
    /// its rows.
    pub(crate) fn reads_a_profiles_fields(&self) -> Option<SteeredBy> {
        let lists = super::access::ListedKinds::of(&self.definition);
        if !self.is_item_table() || !(lists.profiles || lists.translations) {
            return None;
        }
        Some(self.steered_by())
            .filter(|by| !matches!(by, SteeredBy::Fields(names) if names.is_empty()))
    }

    /// What of the base item a filter, a sort or a relationship reads, but for the
    /// columns everybody who may open an item is shown ([`PLAIN_ITEM_COLUMNS`]).
    ///
    /// Only what is certain to read one field is named as that field: a comparison or an
    /// order of `fields.X`, and a tag operator, which reads the field of its name with
    /// `fields.` before it or not. A name that is not known may hold anything, and so may
    /// what the search and plugin operators read, whatever name the filter gives, and the
    /// list a ranked filter became.
    fn steered_by(&self) -> SteeredBy {
        let def = &self.definition;
        let on_base = |alias: Option<&str>| {
            alias.is_none_or(|a| !def.relationships.iter().any(|rel| rel.name == a))
        };
        use super::access::Reads;
        let name = |read: Reads<'_>| match read {
            Reads::Plain => None,
            Reads::Field(name) => Some(Some(name.to_string())),
            Reads::Whole | Reads::Anything => Some(None),
        };
        let column = |field: &str| name(Reads::of(field));
        // The field of each read, `None` in it for one that may be of any.
        let filters = def
            .all_filters()
            .into_iter()
            .filter(|f| {
                on_base(f.table_alias.as_deref())
                    && !matches!(
                        f.operator,
                        FilterOperator::Exists | FilterOperator::NotExists
                    )
            })
            .filter_map(|f| {
                let read = match f.operator {
                    FilterOperator::HasTag
                    | FilterOperator::HasAnyTag
                    | FilterOperator::HasAllTags
                    | FilterOperator::HasTagOrDescendants => name(Reads::of_filter(f)),
                    _ if f.operator.is_column_comparison() => column(&f.field),
                    _ => Some(None),
                };
                // One that is not answered is not in the statement.
                read.filter(|_| self.build_scoped_condition(f, None).is_some())
            });
        let sorts = def
            .sorts
            .iter()
            .filter(|s| on_base(s.table_alias.as_deref()))
            .filter_map(|s| column(&s.field));
        let joined = def.relationships.iter().flat_map(|rel| {
            let local = on_base(rel.local_table.as_deref())
                .then(|| column(&rel.local_field))
                .flatten();
            let conditions = rel
                .conditions
                .iter()
                .filter(|c| c.table_alias.as_deref().is_some_and(|a| on_base(Some(a))))
                .filter_map(|c| column(&c.field));
            local.into_iter().chain(conditions)
        });
        let ranked = def.relevance_order.is_some().then_some(None);
        let read: Option<_> = filters.chain(sorts).chain(joined).chain(ranked).collect();
        read.map_or(SteeredBy::Anything, SteeredBy::Fields)
    }

    /// Returns `true` when the base table is `"item"` — the only table
    /// whose rows have translations.
    pub(crate) fn is_item_table(&self) -> bool {
        self.definition.base_table == "item"
    }

    /// Add a LEFT JOIN to the published translations, as `_tr`, when a language
    /// is set and the base table is `item`.
    ///
    /// An item has at most one translation in a language
    /// (`idx_item_translation_language`), so this does not change result
    /// cardinality. Its own names (`item_id`) are the only new ones, so that a
    /// predicate that names a column of `item` alone still means the base.
    fn add_translation_join(&self, query: &mut SelectStatement) {
        let Some(ref lang) = self.language else {
            return;
        };
        if !self.is_item_table() {
            return;
        }

        let on_condition = Expr::col((Alias::new(&self.definition.base_table), Alias::new("id")))
            .equals((Alias::new("_tr"), Alias::new("item_id")))
            .and(Expr::col((Alias::new("_tr"), Alias::new("language"))).eq(lang.as_str()));

        let published = Query::select()
            .expr_as(Expr::col(Alias::new("host_id")), Alias::new("item_id"))
            .column(Alias::new("language"))
            .column(Alias::new("title"))
            .column(Alias::new("fields"))
            .from(Alias::new("item"))
            .and_where(Expr::col(Alias::new("kind")).eq(crate::content::kind::TRANSLATION_CODE))
            .and_where(Expr::col(Alias::new("status")).eq(1i16))
            .to_owned();
        query.join_subquery(
            sea_query::JoinType::LeftJoin,
            published,
            Alias::new("_tr"),
            on_condition,
        );
    }

    /// The translation's fields as the read lays them over the original's:
    /// without what is the same in every language now, which a translation can
    /// still hold from before it was.
    fn translated_fields_sql(&self) -> String {
        let without = |parts: &Parts| {
            let names = |set: &std::collections::BTreeSet<String>| -> Vec<String> {
                set.iter()
                    .filter(|n| is_safe_identifier(n))
                    .cloned()
                    .collect()
            };
            let mut sql = "\"_tr\".\"fields\"".to_string();
            let shared = names(&parts.shared);
            if !shared.is_empty() {
                sql.push_str(&format!(" - '{{{}}}'::text[]", shared.join(",")));
            }
            // A link held whole from before its title alone was translated: its
            // title goes with the other words ([`translation::title_sql`]).
            let held = names(&parts.titles.intersection(&parts.shared).cloned().collect());
            if !held.is_empty() {
                let words = "\"_tr\".\"fields\"";
                let titles: Vec<String> = held
                    .iter()
                    .map(|name| {
                        let title = translation::title_sql(words, &format!("'{name}'"));
                        format!("'{name}', jsonb_build_object('title', {title})")
                    })
                    .collect();
                sql = format!(
                    "CASE WHEN jsonb_exists_any({words}, '{{{names}}}'::text[]) \
                     THEN {sql} || jsonb_build_object('{key}', \
                          jsonb_strip_nulls(jsonb_build_object({titles})) \
                          || COALESCE({words}->'{key}', '{{}}'::jsonb)) \
                     ELSE {sql} END",
                    names = held.join(","),
                    key = translation::WORDS,
                    titles = titles.join(", "),
                );
                sql = format!("({sql})");
            }
            for name in names(&parts.untitled) {
                sql.push_str(&format!(" #- '{{{},{name}}}'", translation::WORDS));
            }
            format!("({sql})")
        };
        if let Some(item_type) = &self.definition.item_type {
            return self
                .parts
                .get(item_type)
                .map_or_else(|| "\"_tr\".\"fields\"".to_string(), without);
        }
        let arms: String = self
            .parts
            .iter()
            .filter(|(item_type, _)| is_safe_identifier(item_type))
            .map(|(item_type, parts)| format!(" WHEN '{item_type}' THEN {}", without(parts)))
            .collect();
        if arms.is_empty() {
            return "\"_tr\".\"fields\"".to_string();
        }
        let base = &self.definition.base_table;
        format!("CASE \"{base}\".\"type\"{arms} ELSE \"_tr\".\"fields\" END")
    }

    /// The SQL condition that the row's type is one whose `field` is among
    /// what `of` picks of its parts: `None` for no type.
    fn in_parts_sql(
        &self,
        field: &str,
        of: impl Fn(&Parts) -> &std::collections::BTreeSet<String>,
    ) -> Option<String> {
        if let Some(item_type) = &self.definition.item_type {
            let parts = self.parts.get(item_type)?;
            return of(parts).contains(field).then(|| "TRUE".to_string());
        }
        let types: Vec<String> = self
            .parts
            .iter()
            .filter(|(t, parts)| is_safe_identifier(t) && of(parts).contains(field))
            .map(|(t, _)| format!("'{t}'"))
            .collect();
        let base = &self.definition.base_table;
        (!types.is_empty()).then(|| format!("\"{base}\".\"type\" IN ({})", types.join(", ")))
    }

    /// What is shown at `path` of `fields` in the language: `value`, what the
    /// translation holds there itself, or else `base`. Of a field that is shared
    /// it is `base`, and of a link the link with its translated title.
    fn translated_path_sql(&self, table: &str, path: &str, value: String, base: String) -> String {
        let field = path.split('.').next().unwrap_or(path);
        let whole = match self.in_parts_sql(field, |p| &p.shared).as_deref() {
            None => Some(value),
            Some("TRUE") => None,
            Some(shared) => Some(format!("CASE WHEN {shared} THEN NULL ELSE {value} END")),
        };
        let words = self
            .in_parts_sql(field, |p| &p.titles)
            .filter(|_| is_safe_identifier(field))
            .and_then(|titled| {
                let words = "\"_tr\".\"fields\"";
                let original = format!("{}->'{field}'", self.base_fields_sql(table));
                let own = format!(
                    "CASE WHEN jsonb_exists({words}, '{field}') \
                     THEN {words}->'{field}' ELSE {original} END"
                );
                let link = match self.in_parts_sql(field, |p| &p.shared).as_deref() {
                    None => own,
                    Some("TRUE") => original,
                    Some(shared) => {
                        format!("CASE WHEN {shared} THEN {original} ELSE {own} END")
                    }
                };
                let title = translation::title_sql(words, &format!("'{field}'"));
                // An empty title says the link has none in this language.
                let merged = format!(
                    "jsonb_build_object('{field}', ({link}) - 'title' || \
                     jsonb_strip_nulls(jsonb_build_object('title', NULLIF(({title}), '\"\"'::jsonb))))"
                );
                let text = Self::jsonb_path_of(&merged, path)?;
                Some(format!(
                    "CASE WHEN {titled} AND jsonb_typeof({title}) = 'string' \
                     AND jsonb_typeof({link}) = 'object' THEN {text}"
                ))
            });
        let shown = whole.map_or_else(|| base.clone(), |w| Self::coalesce_overlay(&w, &base));
        words.map_or_else(
            || shown.clone(),
            |words| format!("{words} ELSE {shown} END"),
        )
    }

    /// The stage whose pending revisions (B441) a read of this item gather
    /// shows over Live: the first stage read that is not Live. `None` on
    /// Live, or for a gather that is not over items or not stage aware, so
    /// a Live gather's SQL is what it always was.
    fn pending_stage(&self) -> Option<Uuid> {
        if !self.is_item_table() || !self.definition.stage_aware {
            return None;
        }
        self.stage_ids
            .iter()
            .copied()
            .find(|s| *s != crate::models::stage::LIVE_STAGE_ID)
    }

    /// Whether the pending revision overlay applies to `table`.
    fn pending_applies_to(&self, table: &str) -> bool {
        self.pending_stage().is_some() && table == self.definition.base_table
    }

    /// LEFT JOIN the stage's pending revisions, as `_sr` (`item_id`, `title`,
    /// `fields`), when [`Self::pending_stage`] is set: a subquery of
    /// `stage_item_revision` for the stage (its primary key's prefix) joined
    /// to `item_revision` by id, matched on the item. At most one row per
    /// item (the pointer's primary key is stage and item), so the result's
    /// cardinality is unchanged.
    fn add_pending_join(&self, query: &mut SelectStatement) {
        let Some(stage) = self.pending_stage() else {
            return;
        };
        let pending = Query::select()
            .column((Alias::new("_p"), Alias::new("item_id")))
            .column((Alias::new("_r"), Alias::new("title")))
            .column((Alias::new("_r"), Alias::new("fields")))
            .from_as(Alias::new("stage_item_revision"), Alias::new("_p"))
            .join_as(
                sea_query::JoinType::InnerJoin,
                Alias::new("item_revision"),
                Alias::new("_r"),
                Expr::col((Alias::new("_r"), Alias::new("id")))
                    .equals((Alias::new("_p"), Alias::new("revision_id"))),
            )
            .and_where(Expr::col((Alias::new("_p"), Alias::new("stage_id"))).eq(stage))
            .to_owned();
        query.join_subquery(
            sea_query::JoinType::LeftJoin,
            pending,
            Alias::new("_sr"),
            Expr::col((Alias::new(&self.definition.base_table), Alias::new("id")))
                .equals((Alias::new("_sr"), Alias::new("item_id"))),
        );
    }

    /// `table`'s title as the read shows it before any translation: the
    /// stage's pending revision's when [`Self::pending_applies_to`] and it
    /// has one, else the row's.
    fn base_title_sql(&self, table: &str) -> String {
        if self.pending_applies_to(table) {
            format!("COALESCE(\"_sr\".\"title\", \"{table}\".\"title\")")
        } else {
            format!("\"{table}\".\"title\"")
        }
    }

    /// `table`'s fields as the read shows them before any translation, as
    /// [`Self::base_title_sql`].
    fn base_fields_sql(&self, table: &str) -> String {
        if self.pending_applies_to(table) {
            format!("COALESCE(\"_sr\".\"fields\", \"{table}\".\"fields\")")
        } else {
            format!("\"{table}\".\"fields\"")
        }
    }

    /// The translation-overlay rule shared by every SQL projection this
    /// builder emits: the translated expression wins whenever it is
    /// non-NULL (including a key the translation explicitly set to JSON
    /// `null`, which the `||` merge below preserves as a present key), and
    /// the original expression fills the gap only when the translation has
    /// nothing at all. One textual form, reused for the title column, the
    /// whole-`fields` object merge, and individual `fields.x` extractions,
    /// so the three can't drift into different rules.
    fn coalesce_overlay(preferred_sql: &str, fallback_sql: &str) -> String {
        format!("COALESCE({preferred_sql}, {fallback_sql})")
    }

    /// Post-process the generated SQL to replace `item.title` and
    /// `item.fields` references with COALESCE expressions that prefer
    /// translated values.
    ///
    /// Strategy: when SELECT uses `item.*`, we append override columns
    /// that shadow the base columns in the `row_to_json(t)` wrapper.
    /// When specific fields are selected, the overlay is applied inline by
    /// `add_select_fields` via [`Self::select_jsonb_extract_expr`].
    ///
    /// For the `SELECT item.*` case we append:
    /// ```sql
    /// , COALESCE(_tr.title, item.title) AS title
    /// , COALESCE(item.fields || _tr.fields, item.fields) AS fields
    /// ```
    /// (`_tr.fields` less what is shared, [`Self::translated_fields_sql`]). The
    /// words of a part of a field are still under their own key: whoever reads
    /// the rows puts them in place (`super::access::ItemRows::push`).
    ///
    /// The `item.fields || _tr.fields` merge uses PostgreSQL's `||`
    /// operator on JSONB, where the *right* operand wins on a duplicate
    /// key: with the translation on the right, its keys override the
    /// original's, and keys the translation doesn't have fall back to the
    /// original. (A prior version merged with the translation on the
    /// left, which let every original key win instead — the translation
    /// only ever showed through where the original had no key at all.)
    fn apply_translation_coalesce(&self, sql: String) -> String {
        // The SeaQuery output for SELECT item.* produces:
        //   SELECT "item".*
        // We append COALESCE columns that the row_to_json wrapper will
        // pick up (later columns override earlier ones in row_to_json).
        let base = &self.definition.base_table;
        let select_all = format!("SELECT \"{base}\".*");

        if sql.starts_with(&select_all) {
            // A stage's pending revision (B441) is what a translation lays
            // over, and what shows where there is none.
            let base_title = self.base_title_sql(base);
            let base_fields = self.base_fields_sql(base);
            let (title, fields) = if self.language.is_some() {
                let title = Self::coalesce_overlay("\"_tr\".\"title\"", &base_title);
                let merged_fields = format!("{base_fields} || {}", self.translated_fields_sql());
                (title, Self::coalesce_overlay(&merged_fields, &base_fields))
            } else {
                (base_title, base_fields)
            };
            let coalesce_cols =
                format!("{select_all}, {title} AS \"title\", {fields} AS \"fields\"");
            sql.replacen(&select_all, &coalesce_cols, 1)
        } else {
            sql
        }
    }

    /// Add SELECT fields to the query.
    ///
    /// An item gather then also selects the base item's access columns, under
    /// the reserved names of [`ACCESS_COLUMNS`], whatever its own fields are:
    /// the post-fetch item-access pass (Story 3.4) reconstructs each candidate
    /// from those alone, and the gather layer strips them before returning rows.
    fn add_select_fields(&self, query: &mut SelectStatement) {
        let agg = &self.definition.aggregation;
        if agg.is_grouped() {
            for column in &agg.group_by {
                self.select_column(query, &self.definition.base_table, column);
            }
            for aggregate in &agg.aggregates {
                query.expr_as(self.aggregate_expr(aggregate), Alias::new(&aggregate.label));
            }
            return;
        }
        if self.definition.fields.is_empty() {
            // Select all from base table
            query.column((Alias::new(&self.definition.base_table), Asterisk));
            if self.is_item_table() {
                self.select_column(query, &self.definition.base_table, COMMENT_COUNT);
            }
        } else {
            for field in &self.definition.fields {
                let table = field
                    .table_alias
                    .as_deref()
                    .unwrap_or(&self.definition.base_table);

                if let Some(jsonb_path) = field.field_name.strip_prefix("fields.") {
                    // JSONB field extraction, aliased to the key a result row
                    // will carry. `QueryField::result_key` owns that rule so a
                    // reader of the row cannot drift from this projection.
                    let expr = self.select_jsonb_extract_expr(table, jsonb_path);
                    // Those of a base row are decided one by one after it is read,
                    // but for a part of a link, which no longer says where it leads.
                    let expr = match &field.table_alias {
                        Some(alias) => self.unless_unread(alias, jsonb_path, expr),
                        None if jsonb_path.contains('.') => {
                            let name = super::access::governing_field(jsonb_path);
                            Self::unless(self.links_an_item(table, name), expr)
                        }
                        None => expr,
                    };
                    query.expr_as(expr, Alias::new(field.result_key()));
                } else if field.field_name == "title" && self.translation_applies_to(table) {
                    let expr =
                        Self::coalesce_overlay("\"_tr\".\"title\"", &self.base_title_sql(table));
                    query.expr_as(
                        Self::cust_or_null(Some(expr)),
                        Alias::new(field.result_key()),
                    );
                } else if field.field_name == "title" && self.pending_applies_to(table) {
                    query.expr_as(
                        Self::cust_or_null(Some(self.base_title_sql(table))),
                        Alias::new(field.result_key()),
                    );
                } else if field.field_name == "fields" && self.pending_applies_to(table) {
                    // The whole fields object, as a path into it is: the
                    // stage's pending revision over the Live row.
                    query.expr_as(
                        Self::cust_or_null(Some(self.base_fields_sql(table))),
                        Alias::new(field.result_key()),
                    );
                } else if matches!(
                    field.field_name.as_str(),
                    "fields" | super::field_sql::COPY_COLUMN
                ) && field.table_alias.is_some()
                    && self.may_hold_comments(table)
                {
                    let expr = self.declared_fields_of(table, &field.field_name);
                    query.expr_as(expr, Alias::new(&field.field_name));
                } else {
                    self.select_column(query, table, &field.field_name);
                }
            }
        }
        if self.is_item_table() {
            // What the access pass reads, from the base row under names no
            // field of the gather can take, and after them all.
            for (reserved, column) in ACCESS_COLUMNS {
                query.expr_as(
                    Expr::col((Alias::new(&self.definition.base_table), Alias::new(column))),
                    Alias::new(reserved),
                );
            }
        }

        if self.projects_access_fields() {
            let table = &self.definition.base_table;
            let sql = crate::access::sql::declared_fields_sql(
                &format!("\"{table}\".\"type\""),
                &self.base_fields_sql(table),
                &self.access_fields,
            );
            query.expr_as(
                Self::cust_or_null(sql),
                Alias::new(super::access::ACCESS_FIELDS_COLUMN),
            );
        }
    }

    /// Add JOIN clauses.
    fn add_joins(&self, query: &mut SelectStatement) {
        for rel in &self.definition.relationships {
            // A semi join never joins: it is a predicate (`exists_subquery`).
            if rel.mode == RelationshipMode::Exists {
                continue;
            }
            let join_type = match rel.join_type {
                JoinType::Inner => sea_query::JoinType::InnerJoin,
                JoinType::Left => sea_query::JoinType::LeftJoin,
                JoinType::Right => sea_query::JoinType::RightJoin,
            };

            let on_condition = Expr::col((
                Alias::new(
                    rel.local_table
                        .as_deref()
                        .unwrap_or(&self.definition.base_table),
                ),
                Alias::new(&rel.local_field),
            ))
            .equals((Alias::new(&rel.name), Alias::new(&rel.foreign_field)));

            // The row scope, conditions and the site's visibility belong in
            // the ON clause, so a LEFT join keeps its base rows and an INNER
            // join drops them alike. With none of them the join is what it
            // always was.
            let extras = self.relationship_predicates(rel);
            let visible = self.tenant_visibility(rel);
            if extras.is_empty() && visible.is_none() {
                query.join_as(
                    join_type,
                    self.table(super::joinable::sql_table(&rel.target_table)),
                    Alias::new(&rel.name),
                    on_condition,
                );
            } else {
                let mut on = Cond::all().add(on_condition);
                for extra in extras {
                    on = on.add(extra);
                }
                if let Some(visible) = visible {
                    on = on.add(visible);
                }
                query.join_as(
                    join_type,
                    self.table(super::joinable::sql_table(&rel.target_table)),
                    Alias::new(&rel.name),
                    on,
                );
                // A RIGHT join keeps the rows its ON refuses, beside no base
                // row. (No id: a later RIGHT join found no row of this one.)
                if matches!(rel.join_type, JoinType::Right)
                    && let Some(rule) = self.no_hidden_comment(rel)
                {
                    let id = Expr::col((Alias::new(&rel.name), Alias::new("id")));
                    query.and_where(id.is_null().or(rule));
                }
                // The same of a profile, by its tenant.
                if matches!(rel.join_type, JoinType::Right)
                    && let Some(rule) = Self::no_joined_profile(rel)
                {
                    let tenant = Expr::col((Alias::new(&rel.name), Alias::new("tenant_id")));
                    query.and_where(tenant.is_null().or(rule));
                }
            }
        }
    }

    /// What a site sees of a per site table a relationship reaches: its own
    /// rows, and of the tags Live too, the one stage every site shares.
    /// Without a tenant only a relationship from or to `category` is limited
    /// ([`Self::category_of_the_row`]). `None` for a table that is not per
    /// site. Applied to joins and to `exists` subqueries alike.
    fn tenant_visibility(&self, rel: &QueryRelationship) -> Option<Cond> {
        let Some(tid) = self.join_tenant_id else {
            return self.category_of_the_row(rel);
        };
        if !crate::tenant_scope::gathers_per_site(&rel.target_table) {
            return None;
        }
        let tenant_col = Expr::col((Alias::new(&rel.name), Alias::new("tenant_id")));
        Some(match rel.target_table.as_str() {
            "category_tag" => Cond::any().add(tenant_col.eq(tid)).add(
                Expr::col((Alias::new(&rel.name), Alias::new("id")))
                    .eq(crate::models::stage::LIVE_STAGE_ID),
            ),
            _ => Cond::all().add(tenant_col.eq(tid)),
        })
    }

    /// Every site may have a category of one machine name, so a relationship
    /// that names one, or leads from one, stays on the site of the row it
    /// starts from; on the main site's when that row names no site.
    fn category_of_the_row(&self, rel: &QueryRelationship) -> Option<Cond> {
        let local = rel
            .local_table
            .as_deref()
            .unwrap_or(&self.definition.base_table);
        // The name is another relationship's, or the base table's.
        let local_table = self
            .definition
            .relationships
            .iter()
            .find(|r| r.name == local)
            .map_or(local, |r| r.target_table.as_str());
        let per_site = crate::tenant_scope::is_per_site_table;
        let names_category = rel.target_table == "category"
            || (local_table == "category" && per_site(&rel.target_table));
        if !names_category {
            return None;
        }
        let tenant_col = Expr::col((Alias::new(&rel.name), Alias::new("tenant_id")));
        Some(Cond::all().add(if per_site(local_table) {
            tenant_col.equals((Alias::new(local), Alias::new("tenant_id")))
        } else {
            tenant_col.eq(crate::models::tenant::DEFAULT_TENANT_ID)
        }))
    }

    /// The account the viewer's private rows are matched against; `None`
    /// (matching nothing) for an anonymous or absent viewer.
    fn viewer_id(&self) -> Option<Uuid> {
        self.viewer.as_ref().and_then(|v| v.actor().account_id())
    }

    /// Whether a comment type `item_type` this gather reads adds the field `name`.
    pub(crate) fn a_comment_type_adds(&self, item_type: &str, name: &str) -> bool {
        self.added_comment_fields
            .get(item_type)
            .is_some_and(|fields| fields.iter().any(|f| f == name))
    }

    /// That a row of `table` is a comment whose type has no field of the name
    /// `read` reads; `None` where no row is one: of a column, of a field every
    /// comment has, of a table that holds no comments.
    fn undeclared(&self, table: &str, read: super::access::Reads<'_>) -> Option<SimpleExpr> {
        let super::access::Reads::Field(name) = read else {
            return None;
        };
        if crate::content::comment_fields::OWN.contains(&name) || !self.may_hold_comments(table) {
            return None;
        }
        let having: Vec<String> = self
            .added_comment_fields
            .iter()
            .filter(|(_, fields)| fields.iter().any(|f| f == name))
            .map(|(name, _)| name.clone())
            .collect();
        let only = self.definition.item_type.as_ref();
        if table == self.definition.base_table && only.is_some_and(|only| having.contains(only)) {
            return None;
        }
        let column = |name: &str| Expr::col((Alias::new(table), Alias::new(name)));
        let comment = column("kind").eq(crate::content::kind::COMMENT_CODE);
        Some(if having.is_empty() {
            comment
        } else {
            comment.and(column("type").is_not_in(having))
        })
    }

    /// Whether a row of `table`, the base table or a relationship's name, may be
    /// a comment.
    fn may_hold_comments(&self, table: &str) -> bool {
        let kind = crate::content::kind::COMMENT_KIND;
        self.holds_items(table)
            && (table != self.definition.base_table
                || self.definition.kinds.iter().any(|k| k == kind))
    }

    /// That a row of `table` is a comment or a profile whose `Link` field `name` holds
    /// a link to an item, or a profile of a type without that field ([`super::item_links::ItemLinkFields::hold`]).
    fn links_an_item(&self, table: &str, name: &str) -> Option<SimpleExpr> {
        self.item_link_fields
            .hold(table, name, self.may_hold(table))
    }

    /// Which kinds with that rule a row of `table` may be of.
    fn may_hold(&self, table: &str) -> super::item_links::MayHold {
        match table == self.definition.base_table {
            true => super::item_links::MayHold::base_of(&self.definition),
            // A joined profile is nobody's to read ([`Self::no_joined_profile`]).
            false => super::item_links::MayHold {
                comments: self.may_hold_comments(table),
                ..Default::default()
            },
        }
    }

    /// Whether the profiles of the site `tenant` have the field `name`.
    pub(crate) fn a_profile_has(&self, tenant: Uuid, name: &str) -> bool {
        self.item_link_fields.a_profile_has(tenant, name)
    }

    /// That a row of `table` is a comment or a profile holding, in any field, what reads
    /// as nothing in that field: a link to an item, or a value its type has no field
    /// for. `None` where no row is either.
    fn holds_what_is_unread(&self, table: &str) -> Option<SimpleExpr> {
        let of_a_profile = self.item_link_fields.hold_any(table, self.may_hold(table));
        let of_a_comment = self.may_hold_comments(table).then(|| {
            let column = |name: &str| Expr::col((Alias::new(table), Alias::new(name)));
            let comment = column("kind").eq(crate::content::kind::COMMENT_CODE);
            comment.and(Expr::cust_with_exprs(
                "$1 IS DISTINCT FROM $2",
                [
                    self.declared_fields_of(table, "fields"),
                    column("fields").into(),
                ],
            ))
        });
        let found = of_a_comment.into_iter().chain(of_a_profile);
        found.reduce(SimpleExpr::or)
    }

    /// Whether what `path` reads of `row`, a row of `item` this gather gave, reads as
    /// nothing wherever rows are matched by it: [`Self::unread`] for a row that is
    /// read already, whose hidden fields and values under no field are taken out of
    /// it. So an include is matched on no value a filter would not find.
    pub(crate) fn row_reads_empty(
        &self,
        row: &serde_json::Value,
        item: &super::access::RowItem,
        path: &str,
    ) -> bool {
        use super::access::Reads;
        let Some(links) = self.item_link_fields.of_row(item) else {
            return false;
        };
        let links_an_item = |name: &str, value: Option<&serde_json::Value>| {
            links.iter().any(|f| f == name)
                && value.is_some_and(|v| super::item_links::names_an_item(&json_of(v)))
        };
        let whole = row.get("fields").map(json_of);
        let reads = |read: Reads<'_>| match read {
            Reads::Plain | Reads::Anything => false,
            Reads::Field(name) => {
                links_an_item(name, whole.as_ref().and_then(|fields| fields.get(name)))
            }
            Reads::Whole => whole
                .as_ref()
                .and_then(|fields| fields.as_object())
                .is_none_or(|fields| fields.iter().any(|(n, v)| links_an_item(n, Some(v)))),
        };
        // A field the gather lists on its own is in the row under a name of its own,
        // which may be that of a column. One of a joined row is read by its statement.
        let key = path.split_once('.').map_or(path, |(key, _)| key);
        let own = |alias: Option<&str>| alias.is_none_or(|a| a == self.definition.base_table);
        let listed = |field: &super::types::QueryField| {
            own(field.table_alias.as_deref())
                && field.field_name.starts_with("fields.")
                && [key, path].contains(&field.result_key())
                && matches!(Reads::of(&field.field_name), Reads::Field(name)
                    if links_an_item(name, row.get(field.result_key())))
        };
        self.definition.fields.iter().any(listed) || reads(Reads::of(path))
    }

    /// That a row of `table` is a comment or a profile that reads as one holding nothing
    /// in what `read` reads: [`Self::undeclared`], or [`Self::links_an_item`], and for a
    /// column of every field at once either in any of them
    /// ([`Self::holds_what_is_unread`]).
    fn unread(&self, table: &str, read: super::access::Reads<'_>) -> Option<SimpleExpr> {
        let links = match read {
            super::access::Reads::Field(name) => self.links_an_item(table, name),
            super::access::Reads::Whole => self.holds_what_is_unread(table),
            super::access::Reads::Plain | super::access::Reads::Anything => None,
        };
        match (self.undeclared(table, read), links) {
            (Some(gone), Some(links)) => Some(gone.or(links)),
            (gone, links) => gone.or(links),
        }
    }

    /// `value`, or NULL where `gone` holds.
    fn unless(gone: Option<SimpleExpr>, value: SimpleExpr) -> SimpleExpr {
        match gone {
            Some(gone) => Expr::case(gone.not(), value).into(),
            None => value,
        }
    }

    /// `value`, which reads the field `path` of `table`: NULL of a comment or a profile
    /// that reads as holding nothing there ([`Self::unread`]).
    fn unless_unread(&self, table: &str, path: &str, value: SimpleExpr) -> SimpleExpr {
        let read = super::access::Reads::Field(super::access::governing_field(path));
        Self::unless(self.unread(table, read), value)
    }

    /// The column `name` of the relationship `table`, an object of an item's
    /// fields: of a comment, those its type has, but for a `Link` that holds a link
    /// to an item ([`Self::links_an_item`]).
    fn declared_fields_of(&self, table: &str, name: &str) -> SimpleExpr {
        let own = crate::content::comment_fields::OWN;
        let having: serde_json::Map<String, serde_json::Value> = self
            .added_comment_fields
            .iter()
            .map(|(name, fields)| {
                let all = own.map(String::from).into_iter().chain(fields.clone());
                (name.clone(), all.collect())
            })
            .collect();
        let column = |name: &str| Expr::col((Alias::new(table), Alias::new(name)));
        let kept = Expr::cust_with_exprs(
            "(SELECT jsonb_object_agg(f.key, f.value) FROM jsonb_each($1) f \
              WHERE jsonb_exists(COALESCE($2::jsonb -> $3, $4::jsonb), f.key) \
                AND NOT (jsonb_exists(COALESCE($5::jsonb -> $3, '[]'), f.key) \
                         AND COALESCE(jsonb_path_exists($6 -> f.key, $7::jsonpath), FALSE)))",
            [
                column(name).into(),
                Expr::val(serde_json::Value::Object(having).to_string()).into(),
                column("type").into(),
                Expr::val(serde_json::json!(own).to_string()).into(),
                Expr::val(serde_json::json!(self.item_link_fields.comments()).to_string()).into(),
                column("fields").into(),
                Expr::val(super::item_links::TO_AN_ITEM).into(),
            ],
        );
        let comment = column("kind").eq(crate::content::kind::COMMENT_CODE);
        Expr::case(comment, kept).finally(column(name)).into()
    }

    /// The comment types that hide from the viewer a field one of `given` gives them
    /// or one of `chosen` chooses rows by.
    fn comment_types_hiding<'a>(
        &self,
        given: impl Iterator<Item = super::access::Reads<'a>>,
        chosen: impl Iterator<Item = super::access::Reads<'a>>,
    ) -> Vec<String> {
        let (given, chosen): (Vec<_>, Vec<_>) = (given.collect(), chosen.collect());
        self.hidden_comment_fields
            .iter()
            .filter(|(name, fields)| {
                let unchosen = self.unchosen_comment_fields.get(*name);
                given.iter().any(|r| r.any_of(fields))
                    || unchosen.is_some_and(|fields| chosen.iter().any(|r| r.any_of(fields)))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// That a row of `table` is no comment of `types`, whose names no item of
    /// another kind has; `None` for no types.
    ///
    /// Across the sites one's comment type can have the name of another's content
    /// type, so there the kind is asked too.
    fn no_comment_of(&self, table: &str, types: Vec<String>) -> Option<SimpleExpr> {
        if types.is_empty() {
            return None;
        }
        let column = |name: &str| Expr::col((Alias::new(table), Alias::new(name)));
        Some(if self.definition.network_wide {
            column("kind")
                .eq(crate::content::kind::COMMENT_CODE)
                .and(column("type").is_in(types))
                .not()
        } else {
            column("type").is_not_in(types)
        })
    }

    /// Leave out the comments whose type hides from the viewer a field this
    /// gather chooses its rows by, in a filter of its own, an order or a
    /// relationship: which rows are listed and how many would tell what the
    /// field holds.
    fn add_comment_field_rule(&self, query: &mut SelectStatement) {
        if self.hidden_comment_fields.is_empty() {
            return;
        }
        use super::access::Reads;
        let def = &self.definition;
        let on_base = |alias: Option<&str>| {
            alias.is_none_or(|a| !def.relationships.iter().any(|rel| rel.name == a))
        };
        let filters = def
            .all_filters()
            .into_iter()
            // One that is not answered is not in the statement.
            .filter(|f| {
                on_base(f.table_alias.as_deref()) && self.build_scoped_condition(f, None).is_some()
            })
            .map(Reads::of_filter);
        let sorts = def
            .sorts
            .iter()
            .filter(|s| on_base(s.table_alias.as_deref()))
            .map(|s| Reads::of(&s.field));
        let relationships = def.relationships.iter().flat_map(|rel| {
            let local = on_base(rel.local_table.as_deref()).then(|| Reads::of(&rel.local_field));
            let conditions = rel
                .conditions
                .iter()
                .filter(|c| c.table_alias.as_deref().is_some_and(|a| on_base(Some(a))))
                .map(Reads::of_filter);
            local.into_iter().chain(conditions)
        });
        let chosen = filters.chain(sorts).chain(relationships);
        let types = self.comment_types_hiding(std::iter::empty(), chosen);
        if let Some(rule) = self.no_comment_of(&def.base_table, types) {
            query.and_where(rule);
        }
    }

    /// That `rel` reaches no comment whose type hides from the viewer a field
    /// the gather reads through it ([`Self::with_hidden_comment_fields`]).
    fn no_hidden_comment(&self, rel: &QueryRelationship) -> Option<SimpleExpr> {
        if self.hidden_comment_fields.is_empty() || !rel.target_table.eq_ignore_ascii_case("item") {
            return None;
        }
        use super::access::Reads;
        let def = &self.definition;
        let of_rel = |alias: Option<&str>| alias == Some(rel.name.as_str());
        let columns = def
            .fields
            .iter()
            .filter(|f| of_rel(f.table_alias.as_deref()))
            .map(|f| Reads::of(&f.field_name));
        let sorts = def
            .sorts
            .iter()
            .filter(|s| of_rel(s.table_alias.as_deref()))
            .map(|s| s.field.as_str());
        let locals = def
            .relationships
            .iter()
            .filter(|other| of_rel(other.local_table.as_deref()))
            .map(|other| other.local_field.as_str());
        let conditions = def.relationships.iter().flat_map(|other| {
            other
                .conditions
                .iter()
                .filter(|c| of_rel(Some(c.table_alias.as_deref().unwrap_or(&other.name))))
        });
        let filters = def
            .all_filters()
            .into_iter()
            .filter(|f| of_rel(f.table_alias.as_deref()))
            .chain(conditions)
            .map(Reads::of_filter);
        let chosen = std::iter::once(rel.foreign_field.as_str())
            .chain(sorts)
            .chain(locals)
            .map(Reads::of)
            .chain(filters);
        self.no_comment_of(&rel.name, self.comment_types_hiding(columns, chosen))
    }

    /// That `rel` reaches no profile ([`profile_kind::no_joined_profile`]).
    /// Said here and not in the registry of joinable tables, whose entries a
    /// plugin may replace.
    ///
    /// [`profile_kind::no_joined_profile`]: crate::content::profile_kind::no_joined_profile
    fn no_joined_profile(rel: &QueryRelationship) -> Option<SimpleExpr> {
        if !is_safe_identifier(&rel.name) {
            return Some(sql_false());
        }
        crate::content::profile_kind::no_joined_profile(&rel.target_table, &rel.name)
    }

    /// The registered row scope and the `conditions` of `rel`, as predicates
    /// on its alias.
    fn relationship_predicates(&self, rel: &QueryRelationship) -> Vec<SimpleExpr> {
        let mut out = Vec::new();
        out.extend(self.no_hidden_comment(rel));
        if let Some(rule) = Self::no_joined_profile(rel) {
            out.push(rule);
        }
        if let Some(table) = super::joinable::joinable_table(&rel.target_table)
            && let Some(scope) = &table.row_scope
        {
            out.push(scope.predicate(&rel.name, self.viewer_id()));
        }
        for condition in &rel.conditions {
            // A condition that resolves to nothing (a list, an absent URL
            // argument) restricts the relationship; dropping it would widen
            // the join and could multiply rows.
            out.push(
                self.build_scoped_condition(condition, Some(&rel.name))
                    .unwrap_or_else(sql_false),
            );
        }
        out
    }

    /// `[NOT] EXISTS (...)` for the `exists` relationship `name`. An unknown
    /// name restricts (FALSE) rather than widens.
    fn exists_filter(&self, name: &str, negate: bool) -> SimpleExpr {
        let Some(rel) = self
            .definition
            .relationships
            .iter()
            .find(|r| r.name == name && r.mode == RelationshipMode::Exists)
        else {
            tracing::error!(relationship = name, "filter names no exists relationship");
            return sql_false();
        };
        let expr = self.exists_subquery(rel, 1);
        if negate { expr.not() } else { expr }
    }

    /// `EXISTS (SELECT 1 FROM target AS alias WHERE on AND scope AND
    /// conditions AND <nested exists>)`.
    fn exists_subquery(&self, rel: &QueryRelationship, depth: usize) -> SimpleExpr {
        // Validation caps nesting at 3; a definition that never passed it
        // (or a cycle) restricts.
        if depth > 3 {
            return sql_false();
        }
        let mut sub = Query::select();
        sub.expr(Expr::val(1));
        sub.from_as(
            self.table(super::joinable::sql_table(&rel.target_table)),
            Alias::new(&rel.name),
        );
        sub.and_where(
            Expr::col((Alias::new(&rel.name), Alias::new(&rel.foreign_field))).equals((
                Alias::new(
                    rel.local_table
                        .as_deref()
                        .unwrap_or(&self.definition.base_table),
                ),
                Alias::new(&rel.local_field),
            )),
        );
        for predicate in self.relationship_predicates(rel) {
            sub.and_where(predicate);
        }
        if let Some(visible) = self.tenant_visibility(rel) {
            sub.cond_where(visible);
        }
        for child in &self.definition.relationships {
            if child.mode == RelationshipMode::Exists
                && child.local_table.as_deref() == Some(rel.name.as_str())
            {
                sub.and_where(self.exists_subquery(child, depth + 1));
            }
        }
        Expr::exists(sub)
    }

    /// The `exists` relationship a page is read through its keys (B379b), if
    /// the definition has the shape that allows it.
    ///
    /// With `EXISTS` and `ORDER BY created DESC LIMIT 20`, PostgreSQL walks the
    /// sort index backwards and tests each row: fast when the matching rows are
    /// common, a scan of most of the table when they are rare, and it cannot
    /// tell which from its statistics. A keyed page does bounded work either
    /// way: one index probe per key, each reading at most `offset + limit` rows
    /// already in order, merged and cut to the window.
    ///
    /// The shape: the relationship's keys are a small list the viewer owns,
    /// which the registry says by a unique key of the target whose columns but
    /// `foreign_field` the relationship's conditions pin to one value (a user's
    /// follows: `(follower_id, followed_id)` with `follower_id` pinned). Every
    /// other relationship is a semi join too, the sorts are plain base columns
    /// without a null order, the window is shallow ([`KEYED_PAGE_MAX`]), and
    /// no translation, pending revision, grouping or relevance order is read.
    fn keyed_exists(&self, offset: u64, limit: u64) -> Option<&QueryRelationship> {
        let def = &self.definition;
        if limit == 0
            || def.relationships.is_empty()
            || offset.saturating_add(limit) > KEYED_PAGE_MAX
            || def.aggregation.is_set()
            || self.language.is_some()
            || self.pending_stage().is_some()
            || def
                .relevance_order
                .as_ref()
                .is_some_and(|ids| !ids.is_empty())
            || def.sorts.is_empty()
            || def
                .relationships
                .iter()
                .any(|r| r.mode != RelationshipMode::Exists)
            || def.sorts.iter().any(|s| {
                s.as_listed
                    || s.table_alias.is_some()
                    || s.nulls.is_some()
                    || s.field.starts_with("fields.")
                    || !is_safe_identifier(&s.field)
            })
        {
            return None;
        }
        let referenced: HashSet<&str> = def
            .all_filters()
            .into_iter()
            .filter(|f| {
                matches!(
                    f.operator,
                    FilterOperator::Exists | FilterOperator::NotExists
                )
            })
            .map(|f| f.field.as_str())
            .collect();
        def.relationships.iter().find(|rel| {
            rel.local_table.is_none()
                && !referenced.contains(rel.name.as_str())
                && is_safe_identifier(&rel.local_field)
                && !def
                    .relationships
                    .iter()
                    .any(|child| child.local_table.as_deref() == Some(rel.name.as_str()))
                && self.keys_are_pinned(rel)
        })
    }

    /// Whether the conditions of `rel` pin all but `foreign_field` of one of
    /// the target's unique keys to a single value, so the relationship's keys
    /// are distinct and are the one owner's.
    fn keys_are_pinned(&self, rel: &QueryRelationship) -> bool {
        let Some(table) = super::joinable::joinable_table(&rel.target_table) else {
            return false;
        };
        table.unique_keys.iter().any(|key| {
            key.len() > 1
                && key.contains(&rel.foreign_field)
                && key
                    .iter()
                    .filter(|column| **column != rel.foreign_field)
                    .all(|column| {
                        rel.conditions.iter().any(|c| {
                            c.field == *column
                                && c.operator == FilterOperator::Equals
                                && !c.exposed
                                && c.table_alias.as_deref().is_none_or(|a| a == rel.name)
                                && !matches!(c.value, FilterValue::List(_) | FilterValue::Null(()))
                        })
                    })
        })
    }

    /// A page read through the keys of `rel` (see [`Self::keyed_exists`]):
    ///
    /// ```sql
    /// SELECT base.* FROM base WHERE <every predicate but rel>
    ///   AND base.id IN (SELECT x.id FROM (SELECT key FROM target ...) AS gather_keys
    ///     INNER JOIN LATERAL (SELECT base.id, <sort columns> FROM base
    ///       WHERE <every predicate but rel> AND base.local = gather_keys.key
    ///       ORDER BY <sorts> LIMIT offset + limit) AS x ON TRUE
    ///     ORDER BY <sorts> LIMIT limit OFFSET offset)
    ///   ORDER BY <sorts> LIMIT limit
    /// ```
    fn build_keyed_window(&self, rel: &QueryRelationship, offset: u64, limit: u64) -> String {
        let base = Alias::new(&self.definition.base_table);
        let key = Alias::new("key");

        // The viewer's keys, as `exists_subquery` would read them.
        let mut keys = Query::select();
        keys.expr_as(
            Expr::col((Alias::new(&rel.name), Alias::new(&rel.foreign_field))),
            key.clone(),
        );
        keys.from_as(
            self.table(super::joinable::sql_table(&rel.target_table)),
            Alias::new(&rel.name),
        );
        for predicate in self.relationship_predicates(rel) {
            keys.and_where(predicate);
        }
        if let Some(visible) = self.tenant_visibility(rel) {
            keys.cond_where(visible);
        }

        // One key's first `offset + limit` rows, in order.
        let mut probe = self.build_select_skipping(Some(&rel.name));
        probe.clear_selects();
        let mut columns: Vec<&str> = Vec::new();
        for column in self
            .definition
            .sorts
            .iter()
            .map(|s| s.field.as_str())
            .chain(std::iter::once("id"))
        {
            if !columns.contains(&column) {
                columns.push(column);
                self.select_column(&mut probe, &self.definition.base_table, column);
            }
        }
        probe.and_where(
            Expr::col((base.clone(), Alias::new(&rel.local_field)))
                .equals((Alias::new(KEYS_ALIAS), key.clone())),
        );
        self.add_sorts(&mut probe);
        probe.limit(offset + limit);

        // The window of the merged probes.
        let mut window = Query::select();
        window.column((Alias::new("x"), Alias::new("id")));
        window.from_subquery(keys, Alias::new(KEYS_ALIAS));
        window.join_lateral(
            sea_query::JoinType::InnerJoin,
            probe,
            Alias::new("x"),
            Cond::all().add(SimpleExpr::Value(true.into())),
        );
        self.add_sorts_on(&mut window, "x");
        window.limit(limit);
        window.offset(offset);

        let mut query = self.build_select_skipping(Some(&rel.name));
        query.and_where(Expr::col((base, Alias::new("id"))).in_subquery(window));
        self.add_sorts(&mut query);
        query.limit(limit);
        query.to_string(PostgresQueryBuilder)
    }

    /// The definition's sorts (plain base columns, see [`Self::keyed_exists`])
    /// ending on the id, over the columns of the subquery `table`.
    fn add_sorts_on(&self, query: &mut SelectStatement, table: &str) {
        let direction = |d: &SortDirection| match d {
            SortDirection::Asc => Order::Asc,
            SortDirection::Desc => Order::Desc,
        };
        for sort in &self.definition.sorts {
            query.order_by(
                (Alias::new(table), Alias::new(&sort.field)),
                direction(&sort.direction),
            );
        }
        if let Some(last) = self.definition.sorts.last()
            && last.field != "id"
        {
            query.order_by(
                (Alias::new(table), Alias::new("id")),
                direction(&last.direction),
            );
        }
    }

    /// Whether a nested `exists` relationship is applied inside its parent.
    fn is_nested_exists(&self, rel: &QueryRelationship) -> bool {
        rel.local_table.as_deref().is_some_and(|local| {
            self.definition
                .relationships
                .iter()
                .any(|r| r.name == local && r.mode == RelationshipMode::Exists)
        })
    }

    /// AND every `exists` relationship no filter names into the query.
    fn add_unreferenced_exists(&self, query: &mut SelectStatement, skip: Option<&str>) {
        if !self
            .definition
            .relationships
            .iter()
            .any(|r| r.mode == RelationshipMode::Exists)
        {
            return;
        }
        let referenced: HashSet<&str> = self
            .definition
            .all_filters()
            .into_iter()
            .filter(|f| {
                matches!(
                    f.operator,
                    FilterOperator::Exists | FilterOperator::NotExists
                )
            })
            .map(|f| f.field.as_str())
            .collect();
        for rel in &self.definition.relationships {
            if rel.mode == RelationshipMode::Exists
                && !self.is_nested_exists(rel)
                && !referenced.contains(rel.name.as_str())
                && skip != Some(rel.name.as_str())
            {
                query.and_where(self.exists_subquery(rel, 1));
            }
        }
    }

    /// Whether the definition uses relationship modes, conditions or sorts on
    /// a related table: the gathers that get a stable tie breaker.
    fn uses_related_tables(&self) -> bool {
        self.definition
            .sorts
            .iter()
            .any(|s| s.table_alias.is_some())
            || (!self.definition.relationships.is_empty()
                && self
                    .definition
                    .all_filters()
                    .iter()
                    .any(|f| f.table_alias.is_some()))
            || self.definition.relationships.iter().any(|r| {
                r.mode == RelationshipMode::Exists
                    || !r.conditions.is_empty()
                    || r.local_table.is_some()
            })
    }

    /// Add WHERE conditions from filters.
    fn add_filters(&self, query: &mut SelectStatement) {
        let mut equalities: Vec<(String, String)> = Vec::new();
        for filter in &self.definition.filters {
            if let Some(condition) = self.build_filter_condition(filter) {
                query.and_where(condition);
                if let Some(pair) = self.served_text_equality(filter) {
                    equalities.push(pair);
                }
            }
        }
        if let Some(containment) = self.combined_containment(&equalities) {
            query.and_where(containment);
        }
        for group in &self.definition.filter_groups {
            if let Some(condition) = self.build_group_condition(group) {
                query.cond_where(condition);
            }
        }
    }

    /// `(field, value)` when `filter` is an equality on a served text field:
    /// the comparison [`Self::combined_containment`] can repeat.
    fn served_text_equality(&self, filter: &QueryFilter) -> Option<(String, String)> {
        if filter.operator != FilterOperator::Equals || filter.table_alias.is_some() {
            return None;
        }
        let key = self.top_level_key(&filter.field)?;
        if !self.served.contains(key) || self.field_kinds.get(key) != Some(&FieldKind::Text) {
            return None;
        }
        Some((key.to_string(), filter.value.as_string()?))
    }

    /// The equalities in `pairs`, repeated as one containment of the copy
    /// column, which the type's GIN answers by intersecting the fields'
    /// lists of items: `filter_values @> {"a": "x", "b": "y", "c": "z"}`. It
    /// matches exactly the rows the equalities do, since a served text
    /// field's copy is always the same text as a JSON string. `None` below
    /// [`CONTAINMENT_MIN_EQUALITIES`] or without the GIN.
    fn combined_containment(&self, pairs: &[(String, String)]) -> Option<SimpleExpr> {
        if !self.type_gin || pairs.len() < CONTAINMENT_MIN_EQUALITIES {
            return None;
        }
        let placeholders: Vec<(String, String)> = pairs
            .iter()
            .enumerate()
            .map(|(i, (field, _))| (field.clone(), format!("${}::text", i + 1)))
            .collect();
        Some(Expr::cust_with_values(
            field_sql::containment_sql(&self.definition.base_table, &placeholders),
            pairs.iter().map(|(_, value)| value.clone()),
        ))
    }

    /// A filter group's condition, or `None` when it places no constraint: it
    /// is empty, or it is an `or` with a member that places none.
    fn build_group_condition(&self, group: &FilterGroup) -> Option<Cond> {
        let mut cond = match group.conjunction {
            Conjunction::And => Cond::all(),
            Conjunction::Or => Cond::any(),
        };
        let members = group
            .filters
            .iter()
            .map(|f| self.build_filter_condition(f).map(|e| Cond::all().add(e)))
            .chain(group.groups.iter().map(|g| self.build_group_condition(g)));
        let mut any = false;
        for member in members {
            match member {
                Some(member) => {
                    cond = cond.add(member);
                    any = true;
                }
                None if group.conjunction == Conjunction::Or => return None,
                None => {}
            }
        }
        any.then_some(cond)
    }

    /// `function(base.field) AS label`'s expression; `COUNT(*)` with no field.
    fn aggregate_expr(&self, aggregate: &QueryAggregate) -> SimpleExpr {
        let Some(field) = aggregate.field.as_deref() else {
            return Expr::col(Asterisk).count();
        };
        let col = Expr::expr(self.column_expr(&self.definition.base_table, field));
        match aggregate.function {
            AggregateFunction::Count => col.count(),
            AggregateFunction::Sum => col.sum(),
            AggregateFunction::Min => col.min(),
            AggregateFunction::Max => col.max(),
            AggregateFunction::Avg => Func::avg(col).into(),
        }
    }

    /// GROUP BY, HAVING and DISTINCT. `having` compares the aggregate itself,
    /// since PostgreSQL does not read a select alias there.
    fn add_aggregation(&self, query: &mut SelectStatement) {
        let agg = &self.definition.aggregation;
        if agg.distinct {
            query.distinct();
        }
        for column in &agg.group_by {
            query.add_group_by([self.column_expr(&self.definition.base_table, column)]);
        }
        for condition in &agg.having {
            // The validator refuses any other shape; one reaching here
            // restricts rather than widens.
            let compared = self
                .having_condition(condition)
                .unwrap_or_else(|| Expr::val(false).into());
            query.and_having(compared);
        }
    }

    fn having_condition(&self, condition: &QueryFilter) -> Option<SimpleExpr> {
        let aggregate = self.definition.aggregation.aggregate(&condition.field)?;
        let expr = self.aggregate_expr(aggregate);
        let value: SimpleExpr = match condition.value {
            FilterValue::Integer(v) => v.into(),
            FilterValue::Float(v) => v.into(),
            _ => return None,
        };
        Some(match condition.operator {
            FilterOperator::Equals => expr.eq(value),
            FilterOperator::NotEquals => expr.ne(value),
            FilterOperator::GreaterThan => expr.gt(value),
            FilterOperator::LessThan => expr.lt(value),
            FilterOperator::GreaterOrEqual => expr.gte(value),
            FilterOperator::LessOrEqual => expr.lte(value),
            _ => return None,
        })
    }

    /// Build a single filter condition.
    fn build_filter_condition(&self, filter: &QueryFilter) -> Option<SimpleExpr> {
        self.build_scoped_condition(filter, None)
    }

    /// [`Self::build_filter_condition`] for a filter that may read a related
    /// table: its own `table_alias`, else `scope` (the relationship a
    /// condition belongs to), else the base table.
    fn build_scoped_condition(
        &self,
        filter: &QueryFilter,
        scope: Option<&str>,
    ) -> Option<SimpleExpr> {
        let condition = self.build_condition(filter, scope)?;
        let table = filter.table_alias.as_deref().or(scope);
        let table = table.unwrap_or(&self.definition.base_table);
        // A comment or a profile that reads as holding nothing in the field.
        Some(
            match self.unread(table, super::access::Reads::of_filter(filter)) {
                None => condition,
                Some(gone) if filter.operator == FilterOperator::IsNull => condition.or(gone),
                Some(gone) => condition.and(gone.not()),
            },
        )
    }

    /// [`Self::build_scoped_condition`], whether or not the row has the field.
    fn build_condition(&self, filter: &QueryFilter, scope: Option<&str>) -> Option<SimpleExpr> {
        match filter.operator {
            FilterOperator::Exists => return Some(self.exists_filter(&filter.field, false)),
            FilterOperator::NotExists => return Some(self.exists_filter(&filter.field, true)),
            _ => {}
        }
        let alias = filter.table_alias.as_deref().or(scope);
        if alias.is_some() && !filter.operator.is_column_comparison() {
            // Tag, search and plugin operators read the base table.
            return Some(sql_false());
        }
        if alias.is_none()
            && let Some(handled) = self.typed_field_condition(filter)
        {
            return handled;
        }
        let field_expr = self.field_expr_in(&filter.field, alias);

        match &filter.operator {
            FilterOperator::Equals => {
                let value = filter.value.as_string()?;
                Some(field_expr.eq(value))
            }
            FilterOperator::NotEquals => {
                let value = filter.value.as_string()?;
                Some(field_expr.ne(value))
            }
            FilterOperator::Contains => {
                let value = filter.value.as_string()?;
                Some(field_expr.ilike(format!("%{}%", escape_like_wildcards(&value))))
            }
            FilterOperator::StartsWith => {
                let value = filter.value.as_string()?;
                Some(field_expr.like(format!("{}%", escape_like_wildcards(&value))))
            }
            FilterOperator::EndsWith => {
                let value = filter.value.as_string()?;
                Some(field_expr.like(format!("%{}", escape_like_wildcards(&value))))
            }
            FilterOperator::GreaterThan => {
                // Try integer first (Unix timestamps), fall back to string (ISO dates).
                if let Some(v) = filter.value.as_i64() {
                    Some(field_expr.gt(v))
                } else {
                    filter.value.as_string().map(|s| field_expr.gt(s))
                }
            }
            FilterOperator::LessThan => {
                if let Some(v) = filter.value.as_i64() {
                    Some(field_expr.lt(v))
                } else {
                    filter.value.as_string().map(|s| field_expr.lt(s))
                }
            }
            FilterOperator::GreaterOrEqual => {
                if let Some(v) = filter.value.as_i64() {
                    Some(field_expr.gte(v))
                } else {
                    filter.value.as_string().map(|s| field_expr.gte(s))
                }
            }
            FilterOperator::LessOrEqual => {
                if let Some(v) = filter.value.as_i64() {
                    Some(field_expr.lte(v))
                } else {
                    filter.value.as_string().map(|s| field_expr.lte(s))
                }
            }
            FilterOperator::In => {
                // When every value is an explicit UUID (e.g. the `id IN (...)`
                // set produced by semantic-similarity resolution), bind them as
                // `uuid` so the comparison matches a `uuid` column. Binding the
                // canonical strings as text would raise `operator does not
                // exist: uuid = text`. Only triggers for genuine `Uuid`
                // variants, so ordinary string `In` filters are unaffected.
                if let FilterValue::List(items) = &filter.value
                    && !items.is_empty()
                    && items.iter().all(|v| matches!(v, FilterValue::Uuid(_)))
                {
                    let uuids: Vec<Uuid> = items.iter().filter_map(FilterValue::as_uuid).collect();
                    return Some(field_expr.is_in(uuids));
                }
                let values = self.extract_string_list(&filter.value);
                if values.is_empty() {
                    return None;
                }
                Some(field_expr.is_in(values))
            }
            FilterOperator::NotIn => {
                let values = self.extract_string_list(&filter.value);
                if values.is_empty() {
                    return None;
                }
                Some(field_expr.is_not_in(values))
            }
            FilterOperator::IsNull => Some(field_expr.is_null()),
            FilterOperator::IsNotNull => Some(field_expr.is_not_null()),
            // Full-text search using PostgreSQL tsvector
            FilterOperator::FullTextSearch => {
                let value = filter.value.as_string()?;
                if value.is_empty() {
                    return None;
                }
                // Defense-in-depth: validate base_table before interpolation
                if !is_safe_identifier(&self.definition.base_table) {
                    tracing::error!(
                        base_table =
                            &self.definition.base_table[..self.definition.base_table.len().min(64)],
                        "unsafe base table in FTS expression; restricting results"
                    );
                    return Some(sql_false());
                }
                let tsquery = super::full_text_query(&value)?;
                // Use parameterized query to prevent SQL injection
                let table = &self.definition.base_table;
                // An item is found by its comments too, as the site's search finds it.
                if table == "item"
                    && let Some(asked) = self.searches.get(&tsquery)
                {
                    let content = crate::content::kind::CONTENT_KIND;
                    let finds = if self.definition.kinds.iter().all(|k| k == content) {
                        crate::search::entries::Finds::Content
                    } else {
                        crate::search::entries::Finds::EveryKind
                    };
                    let tsquery = |at: usize| format!("to_tsquery('english', ${})", at + 1);
                    let mut found = Cond::all();
                    for part in asked {
                        let sql = match asked.as_slice() {
                            [one] => one.sql(finds, &self.comments_read, &tsquery),
                            _ => part.sql_of_part(finds, &self.comments_read, &tsquery),
                        };
                        found = found.add(Expr::cust_with_values(sql, part.texts().to_vec()));
                    }
                    return Some(found.into());
                }
                let sql = format!("{table}.search_vector @@ to_tsquery('english', $1)");
                Some(Expr::cust_with_values(sql, [tsquery]))
            }
            // Category operators - these need special handling with subqueries
            FilterOperator::HasTag => {
                let uuid = filter.value.as_uuid()?;
                self.build_category_filter(&filter.field, vec![uuid], false)
            }
            FilterOperator::HasAnyTag => {
                let uuids = filter.value.as_uuid_list();
                if uuids.is_empty() {
                    return None;
                }
                self.build_category_filter(&filter.field, uuids, false)
            }
            FilterOperator::HasAllTags => {
                // For "has all", we need AND conditions for each tag
                let uuids = filter.value.as_uuid_list();
                if uuids.is_empty() {
                    return None;
                }
                let mut cond = Cond::all();
                for uuid in uuids {
                    if let Some(expr) = self.build_category_filter(&filter.field, vec![uuid], false)
                    {
                        cond = cond.add(expr);
                    }
                }
                Some(cond.into())
            }
            FilterOperator::HasTagOrDescendants => {
                let uuid = filter.value.as_uuid()?;
                self.build_category_filter(&filter.field, vec![uuid], true)
            }
            FilterOperator::SemanticSimilarity | FilterOperator::Ranked(_) => {
                // A ranked filter needs an async provider call. At query-build time
                // we cannot run an async request, so this operator
                // is resolved at the GatherService level. If it reaches here,
                // the provider found nothing or could not run: no match.
                tracing::warn!(
                    "ranked candidate filter left unresolved (no candidates, or no provider could run); it matches no rows"
                );
                Some(sql_false())
            }
            FilterOperator::Exists | FilterOperator::NotExists => None,
            FilterOperator::Custom(name) => {
                if let Some(ref extensions) = self.extensions
                    && let Some((handler, config)) = extensions.get_filter(name)
                {
                    let ctx = FilterContext {
                        base_table: self.definition.base_table.clone(),
                        stage_id: self.stage_ids.first().copied().unwrap_or(Uuid::nil()),
                    };
                    match handler.build_condition(filter, config, &ctx) {
                        Ok(expr) => return expr,
                        Err(e) => {
                            tracing::error!(
                                filter = name,
                                error = %e,
                                "custom filter handler failed; restricting results"
                            );
                            // Return FALSE to restrict rather than widen query results
                            return Some(sql_false());
                        }
                    }
                }
                tracing::error!(
                    filter = name,
                    "custom filter operator has no registered extension; restricting results"
                );
                // Return FALSE to restrict rather than widen query results
                Some(sql_false())
            }
        }
    }

    /// The key of a top level field (`fields.city` is `city`), when `field`
    /// names one and the key is a safe identifier. A nested path
    /// (`fields.meta.order`) is not one: it has no index and keeps the
    /// generic text reader.
    fn top_level_key<'a>(&self, field: &'a str) -> Option<&'a str> {
        let key = field.strip_prefix("fields.")?;
        (!key.contains('.')
            && is_safe_identifier(key)
            && is_safe_identifier(&self.definition.base_table))
        .then_some(key)
    }

    /// How `key` is read: its declared kind, or, for a field this gather's
    /// item type does not declare, a number when it is compared with one and
    /// text otherwise.
    fn kind_for(&self, key: &str, value: Option<&FilterValue>) -> Option<FieldKind> {
        if let Some(kind) = self.field_kinds.get(key) {
            return Some(*kind);
        }
        let numeric =
            |v: &FilterValue| matches!(v, FilterValue::Integer(_) | FilterValue::Float(_));
        match value {
            Some(FilterValue::List(items)) if !items.is_empty() && items.iter().all(numeric) => {
                Some(FieldKind::Number)
            }
            Some(v) if numeric(v) => Some(FieldKind::Number),
            _ => None,
        }
    }

    /// The SQL reader of `key` as `kind` on the base table: the one
    /// expression [`field_sql::index_ddl`] indexes.
    fn reader_expr(&self, key: &str, kind: FieldKind) -> SimpleExpr {
        Expr::cust(self.read(key, kind))
    }

    /// The containment target of a list field: its list reader for a top
    /// level key, so its GIN index is used; a nested path keeps the plain
    /// extraction it always had. Both names are validated by the caller.
    fn list_target(&self, table: &str, path: &str) -> String {
        if path.contains('.') {
            format!("{table}.fields->'{path}'")
        } else if table == self.definition.base_table {
            self.read(path, FieldKind::List)
        } else {
            field_sql::reader(table, path, FieldKind::List)
        }
    }

    /// Whether the list field `path` on `table` contains `$1`: on the
    /// field's index (the `text[]` form of the copy) when the base table's
    /// field is served, on its jsonb reader otherwise.
    fn list_contains(&self, table: &str, path: &str) -> String {
        if path.contains('.') || table != self.definition.base_table {
            return format!(
                "{} @> json_build_array($1::text)::jsonb",
                self.list_target(table, path)
            );
        }
        let served =
            self.served.contains(path) && self.field_kinds.get(path) == Some(&FieldKind::List);
        field_sql::list_contains(table, path, served, "$1")
    }

    /// One overlap condition for "contains any of `n` values" (`$1`..`$n`)
    /// on a served list field of the base table; `None` when the field is
    /// not served, and the caller ORs [`Self::list_contains`] instead.
    fn list_overlaps(&self, table: &str, path: &str, n: usize) -> Option<String> {
        let served = !path.contains('.')
            && table == self.definition.base_table
            && self.served.contains(path)
            && self.field_kinds.get(path) == Some(&FieldKind::List);
        if !served || n < 2 {
            return None;
        }
        let placeholders: Vec<String> = (1..=n).map(|i| format!("${i}")).collect();
        field_sql::list_overlaps(table, path, true, &placeholders)
    }

    /// The SQL reader of `key` as `kind` on the base table, from the copy
    /// column when the field is served, from `fields` otherwise.
    fn read(&self, key: &str, kind: FieldKind) -> String {
        field_sql::read(
            &self.definition.base_table,
            key,
            kind,
            self.served.contains(key) && self.field_kinds.get(key) == Some(&kind),
        )
    }

    /// A condition on a top level field read as a number or a list, or on a
    /// text field compared with a number. `None` when the generic path below
    /// handles it (text compared with text, and every operator a typed reader
    /// has no meaning for); `Some(None)` places no constraint.
    fn typed_field_condition(&self, filter: &QueryFilter) -> Option<Option<SimpleExpr>> {
        let key = self.top_level_key(&filter.field)?;
        match self.kind_for(key, Some(&filter.value))? {
            FieldKind::Number => self.number_condition(key, filter),
            FieldKind::List => self.list_condition(key, filter),
            FieldKind::Text => self.text_with_number_condition(key, filter),
            FieldKind::Instant => self.instant_condition(key, filter),
        }
    }

    fn number_condition(&self, key: &str, filter: &QueryFilter) -> Option<Option<SimpleExpr>> {
        let expr = self.reader_expr(key, FieldKind::Number);
        let one = || number_value(&filter.value);
        Some(Some(match filter.operator {
            FilterOperator::Equals => expr.eq(one()?),
            FilterOperator::NotEquals => expr.ne(one()?),
            FilterOperator::GreaterThan => expr.gt(one()?),
            FilterOperator::LessThan => expr.lt(one()?),
            FilterOperator::GreaterOrEqual => expr.gte(one()?),
            FilterOperator::LessOrEqual => expr.lte(one()?),
            FilterOperator::In | FilterOperator::NotIn => {
                let values: Vec<SimpleExpr> = match &filter.value {
                    FilterValue::List(items) => {
                        items.iter().map(number_value).collect::<Option<_>>()?
                    }
                    v => vec![number_value(v)?],
                };
                if values.is_empty() {
                    return Some(None);
                }
                if filter.operator == FilterOperator::In {
                    expr.is_in(values)
                } else {
                    expr.is_not_in(values)
                }
            }
            FilterOperator::IsNull => expr.is_null(),
            FilterOperator::IsNotNull => expr.is_not_null(),
            _ => return None,
        }))
    }

    /// Whether the list field holds any of `values`: one overlap when the
    /// field is served, a containment for each value, ORed, otherwise.
    fn contains_any(&self, key: &str, values: &[String]) -> SimpleExpr {
        if let Some(sql) = self.list_overlaps(&self.definition.base_table, key, values.len()) {
            return Expr::cust_with_values(sql, values.iter().cloned());
        }
        let contains = self.list_contains(&self.definition.base_table, key);
        let mut cond = Cond::any();
        for value in values {
            cond = cond.add(Expr::cust_with_values(contains.clone(), [value.clone()]));
        }
        cond.into()
    }

    fn list_condition(&self, key: &str, filter: &QueryFilter) -> Option<Option<SimpleExpr>> {
        let values = self.extract_string_list(&filter.value);
        Some(match filter.operator {
            FilterOperator::Equals | FilterOperator::In => {
                (!values.is_empty()).then(|| self.contains_any(key, &values))
            }
            FilterOperator::NotEquals | FilterOperator::NotIn => {
                (!values.is_empty()).then(|| self.contains_any(key, &values).not())
            }
            FilterOperator::IsNull => Some(self.reader_expr(key, FieldKind::List).is_null()),
            FilterOperator::IsNotNull => Some(self.reader_expr(key, FieldKind::List).is_not_null()),
            _ => return None,
        })
    }

    /// A `DateTime` field compared by its UTC instant. A filter value is an
    /// RFC 3339 instant, or a local time and a zone (`2026-12-01T22:00
    /// America/New_York`), converted first; one that is neither (or names a
    /// time that does not exist) matches nothing rather than widening the
    /// results (a `not_in` list with no usable value drops the condition, as
    /// for any other kind).
    fn instant_condition(&self, key: &str, filter: &QueryFilter) -> Option<Option<SimpleExpr>> {
        let expr = self.reader_expr(key, FieldKind::Instant);
        let boundary = |v: &FilterValue| crate::content::datetime::filter_boundary(&v.as_string()?);
        // A list member part way through a second matches no stored instant.
        let instant = |v: &FilterValue| boundary(v).and_then(|(at, part)| (!part).then_some(at));
        Some(Some(match &filter.operator {
            FilterOperator::IsNull => expr.is_null(),
            FilterOperator::IsNotNull => expr.is_not_null(),
            FilterOperator::In | FilterOperator::NotIn => {
                let values: Vec<String> = match &filter.value {
                    FilterValue::List(items) => items.iter().filter_map(instant).collect(),
                    v => instant(v).into_iter().collect(),
                };
                if values.is_empty() {
                    return Some(if filter.operator == FilterOperator::In {
                        Some(sql_false())
                    } else {
                        None
                    });
                }
                if filter.operator == FilterOperator::In {
                    expr.is_in(values)
                } else {
                    expr.is_not_in(values)
                }
            }
            op => {
                let Some((at, part)) = boundary(&filter.value) else {
                    return Some(Some(sql_false()));
                };
                // Stored instants are whole seconds: against a boundary part
                // way through one, `<` and `<=` both keep the second before
                // it, `>` and `>=` both drop it, and `=` matches nothing.
                match op {
                    FilterOperator::Equals if part => sql_false(),
                    FilterOperator::NotEquals if part => expr.is_not_null(),
                    FilterOperator::GreaterThan | FilterOperator::GreaterOrEqual if part => {
                        expr.gt(at)
                    }
                    FilterOperator::LessThan | FilterOperator::LessOrEqual if part => expr.lte(at),
                    FilterOperator::Equals => expr.eq(at),
                    FilterOperator::NotEquals => expr.ne(at),
                    FilterOperator::GreaterThan => expr.gt(at),
                    FilterOperator::LessThan => expr.lt(at),
                    FilterOperator::GreaterOrEqual => expr.gte(at),
                    FilterOperator::LessOrEqual => expr.lte(at),
                    _ => return None,
                }
            }
        }))
    }

    /// A text field compared with a number: compared with the number's text,
    /// as `text = text`. (Comparing the text reader with an integer is a
    /// PostgreSQL error, `operator does not exist: text >= integer`.)
    fn text_with_number_condition(
        &self,
        key: &str,
        filter: &QueryFilter,
    ) -> Option<Option<SimpleExpr>> {
        let text = match &filter.value {
            FilterValue::Integer(v) => v.to_string(),
            FilterValue::Float(v) => v.to_string(),
            _ => return None,
        };
        let expr = self.reader_expr(key, FieldKind::Text);
        Some(Some(match filter.operator {
            FilterOperator::Equals => expr.eq(text),
            FilterOperator::NotEquals => expr.ne(text),
            FilterOperator::GreaterThan => expr.gt(text),
            FilterOperator::LessThan => expr.lt(text),
            FilterOperator::GreaterOrEqual => expr.gte(text),
            FilterOperator::LessOrEqual => expr.lte(text),
            _ => return None,
        }))
    }

    /// The `ORDER BY` expression of a top level field with a declared kind:
    /// its reader, so the sort reads the index. `None` for an undeclared or
    /// nested field, which keeps [`Self::jsonb_sort_expr`].
    fn typed_sort_expr(&self, field: &str) -> Option<SimpleExpr> {
        let key = self.top_level_key(field)?;
        let kind = self.field_kinds.get(key)?;
        Some(self.reader_expr(key, *kind))
    }

    /// Build expression for a field (handles JSONB paths).
    fn field_expr_in(&self, field: &str, alias: Option<&str>) -> SimpleExpr {
        let table = alias.unwrap_or(&self.definition.base_table);
        if let Some(jsonb_path) = field.strip_prefix("fields.") {
            self.jsonb_extract_expr(table, jsonb_path)
        } else {
            self.column_expr(table, field)
        }
    }

    /// The plain column `field` of `table`; [`COMMENT_COUNT`] of an item is
    /// read where it is kept, and [`LAST_ACTIVITY`] worked out, since `item`
    /// has no such columns.
    fn column_expr(&self, table: &str, field: &str) -> SimpleExpr {
        if field == LAST_ACTIVITY && self.holds_items(table) && is_safe_identifier(table) {
            // Value-free: the text holds the table name checked above and nothing
            // of the request.
            return Expr::cust(crate::content::comment_kind::last_activity_sql(&format!(
                "\"{table}\""
            )));
        }
        if field == COMMENT_COUNT && self.holds_items(table) && is_safe_identifier(table) {
            return comment_count_of(table);
        }
        Expr::col((Alias::new(table), Alias::new(field))).into()
    }

    /// Select [`Self::column_expr`], under the column's own name.
    fn select_column(&self, query: &mut SelectStatement, table: &str, field: &str) {
        if matches!(field, COMMENT_COUNT | LAST_ACTIVITY) && self.holds_items(table) {
            query.expr_as(self.column_expr(table, field), Alias::new(field));
        } else {
            query.column((Alias::new(table), Alias::new(field)));
        }
    }

    /// Whether `table`, the base table or a relationship's name, is `item`.
    fn holds_items(&self, table: &str) -> bool {
        if table == self.definition.base_table {
            return self.is_item_table();
        }
        self.definition
            .relationships
            .iter()
            .any(|r| r.name == table && r.target_table == "item")
    }

    /// Extract a value from a JSONB column, as text.
    ///
    /// Validates table and path components against SQL identifier rules
    /// (defense-in-depth). Returns NULL expression if validation fails.
    fn jsonb_extract_expr(&self, table: &str, path: &str) -> SimpleExpr {
        // A served text field compares its copy: the same text, from the
        // row instead of the compressed document, and the expression its
        // index covers.
        if table == self.definition.base_table
            && self.served.contains(path)
            && self.field_kinds.get(path) == Some(&FieldKind::Text)
            && is_safe_identifier(table)
            && is_safe_identifier(path)
        {
            return Expr::cust(self.read(path, FieldKind::Text));
        }
        Self::cust_or_null(self.jsonb_path_sql(table, path))
    }

    /// The one place raw SQL text (already built from validated identifiers
    /// elsewhere — never a request value) becomes a [`SimpleExpr`]. `None`
    /// becomes the literal `NULL`, the fallback every caller here uses for an
    /// identifier that failed validation.
    fn cust_or_null(sql: Option<String>) -> SimpleExpr {
        match sql {
            Some(sql) => Expr::cust(sql),
            None => Expr::cust("NULL"),
        }
    }

    /// `true` when `table` is the base `item` table and a translation JOIN
    /// is active, i.e. when a `_tr` overlay is meaningful for an expression
    /// read from `table`. A joined relationship table's rows are read as
    /// they are, so its fields are never overlaid.
    fn translation_applies_to(&self, table: &str) -> bool {
        self.language.is_some() && self.is_item_table() && table == self.definition.base_table
    }

    /// Like [`Self::jsonb_extract_expr`], but when a translation overlay
    /// applies to `table` ([`Self::translation_applies_to`]), wraps the
    /// extraction in the same [`Self::coalesce_overlay`] rule
    /// `apply_translation_coalesce` uses for the `SELECT item.*` case, so an
    /// explicit `fields.x` projection shows translated content too.
    ///
    /// Filters and `ORDER BY` call [`Self::jsonb_extract_expr`] directly and
    /// are deliberately unaffected — this gather's language overlay is a
    /// display concern, not a filtering/sorting one.
    fn select_jsonb_extract_expr(&self, table: &str, path: &str) -> SimpleExpr {
        // A DateTime is projected whole (`value`, `zone` and `utc`), not
        // unwrapped to its local text: the zone and the instant are what a
        // row's reader needs to draw it.
        // `field_kinds` describes the base item type, so only the base table
        // (and its stage and translation overlays) is read that way; a joined
        // table's field of the same name keeps its own shape.
        let whole = |t: &str| {
            (self.field_kinds.get(path) == Some(&FieldKind::Instant)
                && (t == self.definition.base_table || t == "_sr" || t == "_tr")
                && is_safe_identifier(t)
                && is_safe_identifier(path))
            .then(|| format!("{t}.fields->'{path}'"))
        };
        let path_sql = |t: &str| whole(t).or_else(|| self.jsonb_path_sql(t, path));
        let Some(mut base_sql) = path_sql(table) else {
            return Self::cust_or_null(None);
        };
        // A stage's pending revision's value (B441), where it has one.
        if self.pending_applies_to(table)
            && let Some(pending_sql) = path_sql("_sr")
        {
            base_sql = format!(
                "CASE WHEN \"_sr\".\"item_id\" IS NOT NULL THEN {pending_sql} ELSE {base_sql} END"
            );
        }
        if self.translation_applies_to(table)
            && let Some(tr_sql) = path_sql("_tr")
        {
            let shown = self.translated_path_sql(table, path, tr_sql, base_sql);
            return Self::cust_or_null(Some(shown));
        }
        Self::cust_or_null(Some(base_sql))
    }

    /// Build the raw `table.fields->>'path'` (or nested `->'a'->>'b'`) SQL
    /// text for a JSONB extraction, validating every identifier component
    /// first. `None` means an unsafe component was rejected (logged by the
    /// caller's choice of fallback — `NULL`).
    fn jsonb_path_sql(&self, table: &str, path: &str) -> Option<String> {
        // Defense-in-depth: validate table name before interpolation
        if !is_safe_identifier(table) {
            tracing::error!(
                table = &table[..table.len().min(64)],
                "unsafe table name in JSONB expression; returning NULL"
            );
            return None;
        }

        Self::jsonb_path_of(&format!("{table}.fields"), path)
    }

    /// [`Self::jsonb_path_sql`] of `column`, a JSONB expression built from
    /// validated identifiers.
    fn jsonb_path_of(column: &str, path: &str) -> Option<String> {
        // The last hop reads through `field_value_text_sql`, which unwraps a
        // `{"value": …}` wrapper the way `scalar_of` does. Earlier hops stay
        // plain `->` — they are always objects to descend into, never a
        // scalar that might be wrapped.
        if path.contains('.') {
            // Nested path: fields->'nested'->(text of last hop)
            let parts: Vec<&str> = path.split('.').collect();
            for part in &parts {
                if !is_safe_identifier(part) {
                    tracing::error!(
                        path = &path[..path.len().min(64)],
                        "unsafe JSONB path component; returning NULL"
                    );
                    return None;
                }
            }
            let mut expr = column.to_string();
            for (i, part) in parts.iter().enumerate() {
                if i == parts.len() - 1 {
                    expr = field_value_text_sql(&expr, &format!("'{part}'"));
                } else {
                    expr = format!("({expr}->'{part}')");
                }
            }
            Some(expr)
        } else {
            if !is_safe_identifier(path) {
                tracing::error!(
                    path = &path[..path.len().min(64)],
                    "unsafe JSONB path; returning NULL"
                );
                return None;
            }
            Some(field_value_text_sql(column, &format!("'{path}'")))
        }
    }

    /// Build a JSONB extraction expression for use in `ORDER BY`.
    ///
    /// The same path as [`Self::jsonb_extract_expr`], extracted with `->`
    /// (jsonb) rather than `->>` (text). The operator is the whole fix: `->>`
    /// hands PostgreSQL a string, so `ORDER BY` compares strings, and a numeric
    /// field sorted ascending comes back 0, 10, 100, 110, ... 20, 200 — the
    /// order a documentation index sorted by `fields.weight` actually rendered
    /// in. jsonb comparison is typed: numbers compare numerically and strings
    /// compare lexically, so one operator is right for both and the query author
    /// declares nothing.
    ///
    /// A separate expression rather than a change to the shared helper: filters
    /// and selects read text on purpose, and `->>` is correct for them.
    ///
    /// Mixed types under one key sort by jsonb's own type ordering
    /// (`Object > Array > Boolean > Number > String > Null`), which groups by
    /// type before it orders within one. That is a data problem surfaced, not
    /// created: under `->>` the same rows sorted by their text spelling, which
    /// only looked orderly.
    ///
    /// # Safety (SQL)
    ///
    /// Every `Expr::cust` below is value-free, which is what the SQL Custom-Expr
    /// Guard's baseline bump records: three are the constant `"NULL"`, and the
    /// two that interpolate build an identifier fragment whose every component
    /// has passed `is_safe_identifier` first. No caller value is ever inlined —
    /// a sort path is a config-supplied field name, not a bound value — so
    /// `Expr::cust_with_values` has nothing to bind. Same discipline as
    /// [`Self::jsonb_extract_expr`].
    fn jsonb_sort_expr(&self, table: &str, path: &str) -> SimpleExpr {
        // Defense-in-depth: validate table name before interpolation
        if !is_safe_identifier(table) {
            tracing::error!(
                table = &table[..table.len().min(64)],
                "unsafe table name in JSONB sort expression; returning NULL"
            );
            return Expr::cust("NULL");
        }

        if path.contains('.') {
            // Nested path: fields->'nested'->(jsonb of last hop)
            let parts: Vec<&str> = path.split('.').collect();
            for part in &parts {
                if !is_safe_identifier(part) {
                    tracing::error!(
                        path = &path[..path.len().min(64)],
                        "unsafe JSONB sort path component; returning NULL"
                    );
                    return Expr::cust("NULL");
                }
            }
            let mut expr = format!("{table}.fields");
            for (i, part) in parts.iter().enumerate() {
                if i == parts.len() - 1 {
                    expr = field_value_jsonb_sql(&expr, &format!("'{part}'"));
                } else {
                    expr = format!("({expr}->'{part}')");
                }
            }
            Expr::cust(expr)
        } else {
            if !is_safe_identifier(path) {
                tracing::error!(
                    path = &path[..path.len().min(64)],
                    "unsafe JSONB sort path; returning NULL"
                );
                return Expr::cust("NULL");
            }
            Expr::cust(field_value_jsonb_sql(
                &format!("{table}.fields"),
                &format!("'{path}'"),
            ))
        }
    }

    /// Build a category filter condition.
    ///
    /// Category tag IDs are stored as a JSONB **array of UUID strings**:
    /// `["uuid1", "uuid2"]`. Uses PostgreSQL's `@>` containment operator
    /// (`field->'col' @> json_build_array(uuid::text)::jsonb`) rather than
    /// the text-extraction `->>`+`IN` approach, which cannot match inside arrays.
    ///
    /// When `include_descendants = true` (i.e. `HasTagOrDescendants`), a
    /// recursive CTE walks `item_tag_parent` to find all descendant
    /// term IDs and checks whether any of them appear in the array.
    fn build_category_filter(
        &self,
        field: &str,
        tag_ids: Vec<uuid::Uuid>,
        include_descendants: bool,
    ) -> Option<SimpleExpr> {
        if tag_ids.is_empty() {
            return None;
        }

        let jsonb_path = field.strip_prefix("fields.").unwrap_or(field);
        let table = &self.definition.base_table;

        // Validate identifiers before SQL interpolation (defense-in-depth).
        if !is_safe_identifier(table) {
            tracing::error!(
                table = &table[..table.len().min(64)],
                "unsafe base_table in category filter; restricting results"
            );
            return Some(sql_false());
        }
        for part in jsonb_path.split('.') {
            if !is_safe_identifier(part) {
                tracing::error!(
                    path = &jsonb_path[..jsonb_path.len().min(64)],
                    "unsafe JSONB path in category filter; restricting results"
                );
                return Some(sql_false());
            }
        }

        if include_descendants {
            // Recursive CTE: walks item_tag_parent from root down to
            // all descendants, then checks JSONB array containment.
            if tag_ids.len() == 1 {
                Some(self.descendants_exists_expr(table, jsonb_path, tag_ids[0]))
            } else {
                let mut cond = Cond::any();
                for uuid in tag_ids {
                    cond = cond.add(self.descendants_exists_expr(table, jsonb_path, uuid));
                }
                Some(cond.into())
            }
        } else {
            // Exact membership, on the list field's index when it has one.
            let contains = self.list_contains(table, jsonb_path);
            if tag_ids.len() == 1 {
                Some(Expr::cust_with_values(contains, [tag_ids[0]]))
            } else if let Some(sql) = self.list_overlaps(table, jsonb_path, tag_ids.len()) {
                Some(Expr::cust_with_values(sql, tag_ids))
            } else {
                // OR: item matches any of the specified tags.
                let mut cond = Cond::any();
                for uuid in tag_ids {
                    cond = cond.add(Expr::cust_with_values(contains.clone(), [uuid]));
                }
                Some(cond.into())
            }
        }
    }

    /// Build an `EXISTS` subquery that uses a recursive CTE to check whether
    /// the JSONB array field contains the given tag UUID **or any of its
    /// descendants** in `item_tag_parent`, one index range per tag reached.
    ///
    /// The generated SQL looks like:
    ///
    /// ```sql
    /// EXISTS (
    ///     WITH RECURSIVE td AS (
    ///         SELECT $1::uuid AS id
    ///         UNION
    ///         SELECT unnest(ARRAY(SELECT e.tag_id FROM item_tag_parent e
    ///                             WHERE e.parent_id = td.id)) FROM td
    ///     )
    ///     SELECT 1 FROM td
    ///     WHERE item.fields->'field_topics'
    ///           @> json_build_array(td.id::text)::jsonb
    /// )
    /// ```
    ///
    /// `UNION`, not `UNION ALL`: a tag of several parents is reached by many
    /// paths, and is walked once.
    ///
    /// # Panics
    ///
    /// Callers must pre-validate `table` and `jsonb_path` with
    /// `is_safe_identifier` before calling this function.
    fn descendants_exists_expr(
        &self,
        table: &str,
        jsonb_path: &str,
        root_uuid: Uuid,
    ) -> SimpleExpr {
        let target = self.list_target(table, jsonb_path);
        Expr::cust_with_values(
            format!(
                "EXISTS (\
                WITH RECURSIVE td AS (\
                    SELECT $1::uuid AS id \
                    UNION \
                    SELECT unnest(ARRAY(SELECT e.tag_id FROM item_tag_parent e \
                                        WHERE e.parent_id = td.id)) FROM td\
                ) \
                SELECT 1 FROM td \
                WHERE {target} \
                      @> json_build_array(td.id::text)::jsonb\
            )"
            ),
            [root_uuid],
        )
    }

    /// Add ORDER BY clauses.
    ///
    /// Relevance ordering takes effect only when a `SemanticSimilarity` filter
    /// produced a ranked candidate set (`relevance_order`) **and** the gather
    /// defines no explicit `sorts`: results are then ordered most-similar-first.
    /// An explicit gather sort always wins — a user sorting a semantic search by
    /// date gets date order, not relevance order.
    fn add_sorts(&self, query: &mut SelectStatement) {
        if self.definition.sorts.is_empty()
            && let Some(ids) = self.definition.relevance_order.as_ref()
            && !ids.is_empty()
        {
            self.add_relevance_order(query, ids);
            return;
        }

        for sort in &self.definition.sorts {
            let table = sort
                .table_alias
                .as_deref()
                .unwrap_or(&self.definition.base_table);
            let order = match sort.direction {
                SortDirection::Asc => Order::Asc,
                SortDirection::Desc => Order::Desc,
            };

            // "As listed": each row's position in the id filter's values.
            // With no ids to place (a contextual list left unanswered, which
            // constrains nothing) the rows are ordered by id instead, so the
            // order stays total and pages neither repeat nor skip a row.
            if sort.as_listed {
                match self.definition.listed_ids().filter(|ids| !ids.is_empty()) {
                    Some(ids) => query.order_by_expr(self.id_position(&ids), order),
                    None => query.order_by(
                        (Alias::new(&self.definition.base_table), Alias::new("id")),
                        order,
                    ),
                };
                continue;
            }

            let null_order = sort.nulls.as_ref().map(|n| match n {
                NullsOrder::First => sea_query::NullOrdering::First,
                NullsOrder::Last => sea_query::NullOrdering::Last,
            });

            if self.definition.aggregation.aggregate(&sort.field).is_some() {
                // An aggregate label is a select alias, which ORDER BY reads.
                let label = Expr::col(Alias::new(&sort.field));
                if let Some(nulls) = null_order {
                    query.order_by_expr_with_nulls(label.into(), order, nulls);
                } else {
                    query.order_by_expr(label.into(), order);
                }
            } else if sort.field.starts_with("fields.") {
                let jsonb_path = &sort.field[7..];
                let typed = if sort.table_alias.is_none() {
                    self.typed_sort_expr(&sort.field)
                } else {
                    None
                };
                let expr = typed.unwrap_or_else(|| self.jsonb_sort_expr(table, jsonb_path));
                let expr = self.unless_unread(table, jsonb_path, expr);
                if let Some(nulls) = null_order {
                    query.order_by_expr_with_nulls(expr, order, nulls);
                } else {
                    query.order_by_expr(expr, order);
                }
            } else {
                let gone = self.unread(table, super::access::Reads::of(&sort.field));
                let expr = Self::unless(gone, self.column_expr(table, &sort.field));
                if let Some(nulls) = null_order {
                    query.order_by_expr_with_nulls(expr, order, nulls);
                } else {
                    query.order_by_expr(expr, order);
                }
            }
        }

        // A sort on ties is not a page: PostgreSQL orders tied rows as it
        // likes, and differently for a different LIMIT and OFFSET, so two
        // pages (or the access pass's counting scan and a page's window)
        // could disagree and a reader see a row twice and another never.
        // Every item gather, and every gather on related tables, ends on the
        // base id, in the direction of the last sort (ascending when it has
        // none), unless its sorts already end there.
        if let Some(order) = self.tie_breaker_order() {
            query.order_by(
                (Alias::new(&self.definition.base_table), Alias::new("id")),
                order,
            );
        }
    }

    /// The direction of the base `id` the sorts end on, or `None` when the
    /// order is already total or `id` is not in scope.
    ///
    /// A grouped or distinct gather (`aggregation`) keeps its own order: its
    /// rows are groups, and the base `id` is neither grouped nor selected, so
    /// it cannot be named in `ORDER BY`; its ties are its groups' business. A
    /// gather on a table other than `item` gets it only with related tables in
    /// play, as before: such a table is not known to have an `id`.
    fn tie_breaker_order(&self) -> Option<Order> {
        if self.definition.aggregation.is_set()
            || !(self.definition.base_table == "item" || self.uses_related_tables())
        {
            return None;
        }
        match self.definition.sorts.last() {
            Some(last) if last.field == "id" && last.table_alias.is_none() => None,
            Some(last) => Some(match last.direction {
                SortDirection::Asc => Order::Asc,
                SortDirection::Desc => Order::Desc,
            }),
            None if self.definition.base_table == "item" => Some(Order::Asc),
            None => None,
        }
    }

    /// Emit `ORDER BY array_position(ARRAY[...]::uuid[], <base>.id)` so rows are
    /// returned in the relevance order produced by the semantic pre-pass
    /// (most-similar-first). Every returned row matches the companion
    /// `id IN (...)` predicate, so `array_position` is never NULL here.
    ///
    /// # Safety (SQL)
    ///
    /// The candidate ids are `uuid::Uuid`, whose `Display` impl produces only
    /// hex digits and hyphens — safe for direct interpolation into SQL literals
    /// (the same rationale as `CategoryHierarchyQuery::descendants_cte`).
    /// `base_table` is a trusted config/plugin-supplied identifier, quoted the
    /// same way SeaQuery quotes it elsewhere.
    fn add_relevance_order(&self, query: &mut SelectStatement, ids: &[Uuid]) {
        query.order_by_expr(self.id_position(ids), Order::Asc);
    }

    /// `array_position(ARRAY[...]::uuid[], <base>.id)`: each row's place in
    /// `ids`, for the relevance order and the "as listed" sort.
    ///
    /// # Safety (SQL)
    ///
    /// As [`Self::add_relevance_order`]: the ids are typed `Uuid`, whose
    /// `Display` is hex digits and hyphens only, and `base_table` a checked
    /// identifier.
    fn id_position(&self, ids: &[Uuid]) -> sea_query::SimpleExpr {
        let array_literal = ids
            .iter()
            .map(|id| format!("'{id}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let id_col = format!("\"{}\".\"id\"", self.definition.base_table);
        Expr::cust(format!(
            "array_position(ARRAY[{array_literal}]::uuid[], {id_col})"
        ))
    }

    /// Extract a list of strings from a FilterValue.
    fn extract_string_list(&self, value: &FilterValue) -> Vec<String> {
        match value {
            FilterValue::List(items) => items.iter().filter_map(|v| v.as_string()).collect(),
            FilterValue::String(s) => vec![s.clone()],
            FilterValue::Uuid(u) => vec![u.to_string()],
            _ => Vec::new(),
        }
    }
}

/// Reads a `fields` JSONB value as SQL text: the payload of a `{"value": …}`
/// wrapper when the value carries one, otherwise the bare value itself.
///
/// Mirrors `scalar_of` in `crates/kernel/src/content/field_value.rs` — the
/// one place that owns a field value's shapes — and the `item_search_vector`
/// SQL function (`crates/kernel/migrations/20261125000002_search_switches.sql`),
/// which reads the same shape for full-text indexing. Importers and plugins
/// legitimately store either shape, so one reader has to understand both:
/// `column->key->'value'` is `NULL` on a bare scalar (it is not an object),
/// so `COALESCE` falls through to `column->>key`; on a wrapper it is the
/// wrapped payload.
///
/// `column` is the JSONB column expression (e.g. `"item.fields"`), already
/// built from components that passed [`is_safe_identifier`]. `key` is the
/// key to look up: a quoted literal (`"'city'"`) for a config-supplied field
/// name already validated the same way, or a bind placeholder (`"$1"`) for a
/// key supplied at query time — PostgreSQL accepts either as the right-hand
/// side of `->`/`->>`.
pub(super) fn field_value_text_sql(column: &str, key: &str) -> String {
    field_sql::text_sql(column, key)
}

/// The `jsonb` twin of [`field_value_text_sql`], for `ORDER BY`: reads the
/// same payload but as `jsonb` rather than text, so a wrapped number still
/// sorts numerically.
fn field_value_jsonb_sql(column: &str, key: &str) -> String {
    field_sql::json_sql(column, key)
}

/// A filter value as a SQL number: an integer, a float, or a string that
/// spells one. `None` for anything else.
fn number_value(value: &FilterValue) -> Option<SimpleExpr> {
    match value {
        FilterValue::Integer(v) => Some((*v).into()),
        FilterValue::Float(v) if v.is_finite() => Some((*v).into()),
        FilterValue::String(s) => {
            let s = s.trim();
            if let Ok(v) = s.parse::<i64>() {
                Some(v.into())
            } else {
                s.parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(Into::into)
            }
        }
        _ => None,
    }
}

/// A value of a row as JSON: a column of its own gives the text of it.
fn json_of(value: &serde_json::Value) -> serde_json::Value {
    let text = value.as_str();
    let read = text.and_then(|text| serde_json::from_str(text).ok());
    read.unwrap_or_else(|| value.clone())
}

/// Escape SQL LIKE wildcard characters (`%`, `_`, `\`) in a value.
fn escape_like_wildcards(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Builder for creating category hierarchy subqueries.
#[allow(dead_code)]
pub struct CategoryHierarchyQuery;

#[allow(dead_code)]
impl CategoryHierarchyQuery {
    /// Build a recursive CTE to get a tag and all its descendants.
    /// Returns the SQL for the WITH clause that can be prepended to the main query.
    ///
    /// # Safety (SQL)
    ///
    /// `tag_id` is `uuid::Uuid` whose `Display` impl only produces hex digits
    /// and hyphens — safe for direct interpolation into SQL literals.
    pub fn descendants_cte(tag_id: uuid::Uuid) -> String {
        format!(
            r#"WITH RECURSIVE tag_descendants AS (
    SELECT '{tag_id}'::uuid as id
    UNION
    SELECT e.tag_id
    FROM item_tag_parent e
    INNER JOIN tag_descendants d ON e.parent_id = d.id
)"#
        )
    }

    /// Build a filter expression that checks if a JSONB field is in the descendants CTE.
    ///
    /// Validates `field_path` against SQL identifier rules (defense-in-depth).
    /// Returns `FALSE` expression if validation fails.
    pub fn in_descendants_expr(field_path: &str) -> SimpleExpr {
        if !is_safe_identifier(field_path) {
            tracing::error!(
                field_path = &field_path[..field_path.len().min(64)],
                "unsafe field path in descendants expression"
            );
            return sql_false();
        }
        Expr::cust(format!(
            "(fields->>'{field_path}')::uuid IN (SELECT id FROM tag_descendants)"
        ))
    }
}

/// How many comments a visitor of a row of `items`, the item table under the
/// name the statement gives it, sees: `aggregate::comment_count_sql`, as an
/// expression.
fn comment_count_of(items: &str) -> SimpleExpr {
    // A relationship may be called `_n` too, and the count is then read under a
    // name none can have.
    let counts = if items == "_n" { "the counts" } else { "_n" };
    let row = |column: &str| Expr::col((Alias::new(counts), Alias::new(column)));
    let count = Query::select()
        .column((Alias::new(counts), Alias::new("value")))
        .from_as(Alias::new("item_aggregate"), Alias::new(counts))
        .and_where(row("name").eq(crate::aggregate::COMMENTS))
        .and_where(
            row("key")
                .eq(Expr::col((Alias::new(items), Alias::new("id"))).cast_as(Alias::new("text"))),
        )
        .and_where(row("scope").eq(crate::aggregate::PUBLIC))
        .take();
    let count = SimpleExpr::SubQuery(
        None,
        Box::new(sea_query::SubQueryStatement::SelectStatement(count)),
    );
    Func::coalesce([count, Expr::value(0)]).into()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Tests marked `SECURITY REGRESSION TEST` verify fixes for specific security
    //! findings from Epic 27. Do not remove without security review.

    /// SECURITY REGRESSION TEST (BG11 part 14): the rule that a joined row is no
    /// profile reads the item a translation is of under a name of its own. No
    /// relationship can have that name, so none can stand in for that item: a
    /// definition that uses it is refused, and one that got past the check
    /// joins nothing.
    #[test]
    fn no_relationship_has_the_name_the_profile_rule_reads_under() {
        let own = crate::content::profile_kind::ORIGINAL;
        for name in [own.to_string(), format!("\"{own}\"")] {
            for table in ["item", "item_translation"] {
                let definition: QueryDefinition = serde_json::from_value(serde_json::json!({
                    "base_table": "item",
                    "relationships": [{ "name": name, "target_table": table,
                        "local_field": "id", "foreign_field": "host_id" }]
                }))
                .unwrap();
                let errors = crate::gather::GatherService::validate_definition(&definition);
                assert!(
                    errors.iter().any(|e| e.contains("invalid characters")),
                    "{name}: {errors:?}"
                );
                let sql = GatherQueryBuilder::new(definition, Uuid::nil()).build(1, 10);
                assert!(
                    sql.contains("AND FALSE") || sql.contains("AND (FALSE)"),
                    "{sql}"
                );
            }
        }
    }

    use super::*;
    use crate::gather::types::{QueryField, QueryFilter, QuerySort};
    use crate::models::stage::LIVE_STAGE_ID;

    /// A projection reads the base type's DateTime whole, but a joined table's
    /// field of the same name is not that type's and keeps its own shape.
    #[test]
    fn only_the_base_table_projects_a_date_time_whole() {
        use sea_query::{PostgresQueryBuilder, Query};
        let builder =
            GatherQueryBuilder::new(QueryDefinition::default(), LIVE_STAGE_ID).with_field_kinds(
                HashMap::from([("field_when".to_string(), FieldKind::Instant)]),
            );
        let sql = |table: &str| {
            Query::select()
                .expr(builder.select_jsonb_extract_expr(table, "field_when"))
                .to_string(PostgresQueryBuilder)
        };
        assert!(
            sql("item").contains("item.fields->'field_when'"),
            "{}",
            sql("item")
        );
        assert!(!sql("item").contains("->>"), "{}", sql("item"));
        assert!(
            sql("r1").contains("->>") || sql("r1").contains("value"),
            "{}",
            sql("r1")
        );
        assert!(
            !sql("r1").contains("r1.fields->'field_when')"),
            "{}",
            sql("r1")
        );
    }

    /// A sort and a filter on a field of a comment type that is no `Link` read it
    /// as the field's index does: nothing is asked of the value first, or a sort
    /// of 100,000 comments reads them all.
    #[test]
    fn golden_a_comments_field_that_is_no_link_is_read_as_its_index_does() {
        const ONE: &str = "SELECT \"item\".\"id\", \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" \
             FROM \"item\" \
             WHERE (COALESCE(item.fields->'mood'->>'value', item.fields->>'mood')) = 'glad' \
             AND \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' \
             AND (item.kind NOT IN (4, 8) AND item.kind IN (SELECT code FROM item_kind \
             WHERE name IN ('comment'))) \
             AND \"item\".\"type\" = 'review' \
             ORDER BY COALESCE(item.fields->'mood'->>'value', item.fields->>'mood') ASC, \"item\".\"id\" ASC LIMIT 10 OFFSET 0";
        const MIXED: &str = "SELECT \"item\".\"id\", \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" \
             FROM \"item\" \
             WHERE (COALESCE(item.fields->'mood'->>'value', item.fields->>'mood')) = 'glad' \
             AND (NOT (\"item\".\"kind\" = 1 \
             AND \"item\".\"type\" NOT IN ('review'))) \
             AND \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' \
             AND (item.kind NOT IN (4, 8) AND item.kind IN (SELECT code FROM item_kind \
             WHERE name IN ('comment'))) \
             ORDER BY (CASE WHEN (NOT (\"item\".\"kind\" = 1 \
             AND \"item\".\"type\" NOT IN ('review'))) THEN COALESCE(item.fields->'mood'->>'value', item.fields->>'mood') END) ASC, \"item\".\"id\" ASC LIMIT 10 OFFSET 0";
        let definition: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "item", "item_type": "review", "kinds": ["comment"],
            "fields": [{ "field_name": "id" }],
            "filters": [{ "field": "fields.mood", "operator": "equals", "value": "glad" }],
            "sorts": [{ "field": "fields.mood", "direction": "asc" }],
        }))
        .expect("a gather");
        let mut mixed = definition.clone();
        mixed.item_type = None;
        let sql = |definition: QueryDefinition| {
            GatherQueryBuilder::new(definition, LIVE_STAGE_ID)
                .with_field_kinds(HashMap::from([("mood".to_string(), FieldKind::Text)]))
                .with_added_comment_fields(std::collections::BTreeMap::from([(
                    "review".to_string(),
                    vec!["mood".to_string(), "see".to_string()],
                )]))
                .build(1, 10)
        };
        assert_eq!([sql(definition), sql(mixed)], [ONE, MIXED]);
    }

    // ── P11g / D-54 GOLDEN-SQL FENCE ──
    //
    // These lock the byte-exact SQL emitted for representative **Item** gathers so
    // the lightweight-record generalization can never silently alter it. The
    // record path is gated on `record_type`/`with_record_published`, and the Item
    // branch of `add_access_predicate` is unchanged — these tests are the proof.
    // A deliberate item-SQL change updates the golden string with review; an
    // accidental one fails here.

    #[test]
    fn golden_item_star_gather_sql_is_byte_stable() {
        use crate::tap::UserContext;
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.city".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::String("Barga".to_string()),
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
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_viewer(Some(UserContext::anonymous()))
            .build(1, 10);
        assert_eq!(
            sql,
            "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE \
             (COALESCE(item.fields->'city'->>'value', item.fields->>'city')) = 'Barga' \
             AND \"item\".\"status\" = 1 AND \"item\".\"stage_id\" = \
             '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) AND \"item\".\"type\" = 'blog' \
             ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC LIMIT 10 OFFSET 0"
        );
    }

    /// What the access pass reads is the base row's, under the kernel's own
    /// names and after the gather's fields, whatever the gather calls them:
    /// no field stands in for one, and the plain columns are selected only
    /// where the gather asks for them.
    #[test]
    fn the_access_columns_are_the_base_rows_whatever_a_field_is_called() {
        let access: Vec<String> = ACCESS_COLUMNS
            .iter()
            .map(|(reserved, column)| format!("\"item\".\"{column}\" AS \"{reserved}\""))
            .collect();
        let access = format!("{} FROM \"item\"", access.join(", "));
        for (_, column) in ACCESS_COLUMNS {
            for field in [
                serde_json::json!({"field_name": column, "table_alias": "other"}),
                serde_json::json!({"field_name": format!("fields.{column}")}),
                serde_json::json!({"field_name": "fields.x", "label": column}),
                serde_json::json!({"field_name": "title", "label": column}),
                serde_json::json!({"field_name": "title"}),
            ] {
                let def: QueryDefinition = serde_json::from_value(serde_json::json!({
                    "base_table": "item",
                    "fields": [{"field_name": "title"}, field],
                }))
                .expect("definition");
                let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);
                assert!(sql.contains(&access), "{sql}");
                assert!(
                    !sql.contains(&format!("\"item\".\"{column}\", ")),
                    "{column} is selected twice: {sql}"
                );
            }
        }
        // Another table's rows are not items.
        let def: QueryDefinition =
            serde_json::from_value(serde_json::json!({"base_table": "role"})).expect("definition");
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);
        assert!(!sql.contains("_access_"), "{sql}");
    }

    /// The sorts of an item gather end on its id (B399), so pages of tied
    /// rows are one order: in the last sort's direction, ascending with no
    /// sort, and not again when the sorts already end there.
    #[test]
    fn item_sorts_end_on_the_id() {
        let order_by = |sorts: Vec<(&str, SortDirection)>| {
            let def = QueryDefinition {
                base_table: "item".to_string(),
                sorts: sorts
                    .into_iter()
                    .map(|(field, direction)| QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: field.to_string(),
                        direction,
                        nulls: None,
                    })
                    .collect(),
                ..Default::default()
            };
            let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);
            sql.split(" ORDER BY ")
                .nth(1)
                .map(|tail| tail.trim_end_matches(" LIMIT 10 OFFSET 0").to_string())
        };
        assert_eq!(
            order_by(vec![("status", SortDirection::Asc)]).as_deref(),
            Some("\"item\".\"status\" ASC, \"item\".\"id\" ASC")
        );
        assert_eq!(order_by(vec![]).as_deref(), Some("\"item\".\"id\" ASC"));
        assert_eq!(
            order_by(vec![("id", SortDirection::Desc)]).as_deref(),
            Some("\"item\".\"id\" DESC")
        );
    }

    /// A grouped gather keeps its own order: the base id is not in scope.
    /// (Validation refuses grouping on content; the builder must not depend
    /// on that.)
    #[test]
    fn grouped_sorts_do_not_end_on_the_id() {
        let def: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "item",
            "fields": [{"field_name": "type"}],
            "group_by": ["type"],
            "sorts": [{"field": "type", "direction": "asc"}]
        }))
        .expect("definition");
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);
        assert!(!sql.contains("\"id\" ASC"), "{sql}");
    }

    #[test]
    fn golden_item_count_sql_is_byte_stable() {
        use crate::tap::UserContext;
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_viewer(Some(UserContext::anonymous()))
            .build_count();
        assert_eq!(
            sql,
            "SELECT COUNT(*) FROM \"item\" WHERE \"item\".\"status\" = 1 \
             AND \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) \
             AND \"item\".\"type\" = 'blog'"
        );
    }

    /// A type grant under its older name lets the item check show the
    /// anonymous visitor an unpublished item of the type, so Gather does
    /// not narrow them to published rows; `access content` alone does.
    #[test]
    fn a_legacy_type_grant_keeps_unpublished_candidates_for_the_anonymous() {
        use crate::tap::UserContext;
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("article".to_string()),
            ..Default::default()
        };
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec![
            "access content".to_string(),
            "view article content".to_string(),
        ];
        let sql = GatherQueryBuilder::new(def.clone(), LIVE_STAGE_ID)
            .with_viewer(Some(anonymous))
            .build_count();
        assert!(!sql.contains("\"status\""), "{sql}");

        let mut plain = UserContext::anonymous();
        plain.permissions = vec!["access content".to_string()];
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_viewer(Some(plain))
            .build_count();
        assert!(sql.contains("\"item\".\"status\" = 1"), "{sql}");
    }

    /// A media row is decided by the media rule alone: a gather listing media
    /// narrows content rows by status and by group rules, never media rows
    /// (an unpublished media item a published post uses is visible, and no
    /// group governs a media item), and on the exact path decides media rows
    /// by the rule's media part outside the group predicate.
    #[test]
    fn a_media_listing_narrows_content_rows_alone() {
        use crate::tap::UserContext;
        let def = QueryDefinition {
            base_table: "item".to_string(),
            kinds: vec!["media".to_string()],
            ..Default::default()
        };
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        // The scan's narrowing: status and the group predicate hold for
        // content rows alone.
        let scan = GatherQueryBuilder::new(def.clone(), LIVE_STAGE_ID)
            .with_viewer(Some(anonymous.clone()))
            .with_group_predicate(Some(crate::group::GroupPredicate::nothing()))
            .build_count();
        assert!(scan.contains("WHERE ((item.kind = 5) OR (FALSE)) AND ((item.kind = 5) OR \"item\".\"status\" = 1)"), "{scan}");
        // The exact path, for a holder of `access media overview` and a
        // group predicate that admits no content row.
        let overview = UserContext::authenticated(
            uuid::Uuid::now_v7(),
            vec!["access media overview".to_string()],
        );
        let rule = crate::access::sql::site_rule_sql(
            &crate::access::ViewerFacts::of(&overview),
            "view",
            &[],
            "NULL",
        );
        let exact = GatherQueryBuilder::new(def.clone(), LIVE_STAGE_ID)
            .with_viewer(Some(overview))
            .with_group_predicate(Some(crate::group::GroupPredicate::nothing()))
            .with_site_rule(Some(rule))
            .build_count();
        assert!(
            exact.contains("WHERE ((((FALSE) AND ((FALSE) OR TRUE)) OR item.kind = 5))"),
            "{exact}"
        );
        // A content listing narrows as before.
        let content = GatherQueryBuilder::new(
            QueryDefinition {
                base_table: "item".to_string(),
                ..Default::default()
            },
            LIVE_STAGE_ID,
        )
        .with_viewer(Some(anonymous))
        .with_group_predicate(Some(crate::group::GroupPredicate::nothing()))
        .build_count();
        assert!(
            content.contains("WHERE (FALSE) AND \"item\".\"status\" = 1"),
            "{content}"
        );
    }

    #[test]
    fn record_gather_emits_published_predicate_no_item_only_clauses() {
        use crate::tap::UserContext;
        // A lightweight-record gather post-resolution: base_table swapped,
        // stage_aware cleared, no item_type, published column supplied.
        let def = QueryDefinition {
            base_table: "conf_records".to_string(),
            stage_aware: false,
            record_type: Some("conference".to_string()),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "created_at".to_string(),
                direction: SortDirection::Desc,
                nulls: None,
            }],
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_viewer(Some(UserContext::anonymous()))
            .with_record_published(Some("is_public".to_string()))
            .build(1, 10);
        // Targets the record table, filters on the record's published column, and
        // carries NONE of the item-only machinery (status / stage_id / type /
        // translations).
        assert!(sql.contains("FROM \"conf_records\""), "{sql}");
        assert!(
            sql.contains("\"conf_records\".\"is_public\" = TRUE"),
            "{sql}"
        );
        assert!(!sql.contains("status"), "{sql}");
        assert!(!sql.contains("stage_id"), "{sql}");
        assert!(!sql.contains("_tr"), "{sql}");
        assert!(!sql.contains("\"type\""), "{sql}");
    }

    #[test]
    fn record_gather_admin_sees_all_no_published_predicate() {
        use crate::tap::UserContext;
        let def = QueryDefinition {
            base_table: "conf_records".to_string(),
            stage_aware: false,
            record_type: Some("conference".to_string()),
            ..Default::default()
        };
        let admin =
            UserContext::administrator(uuid::Uuid::now_v7(), vec!["administer site".to_string()]);
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_viewer(Some(admin))
            .with_record_published(Some("is_public".to_string()))
            .build(1, 10);
        assert!(sql.contains("FROM \"conf_records\""), "{sql}");
        assert!(!sql.contains("is_public"), "admin sees all rows: {sql}");
    }

    /// A site's own administrator sees all of the site's rows, and of a table
    /// that is read for no one site only the published ones (B656).
    #[test]
    fn record_gather_shows_a_sites_administrator_only_their_sites_drafts() {
        use crate::tap::UserContext;
        let build = |tenant: Option<Uuid>| {
            let def = QueryDefinition {
                base_table: "conf_records".to_string(),
                stage_aware: false,
                record_type: Some("conference".to_string()),
                ..Default::default()
            };
            let owner =
                UserContext::administrator(uuid::Uuid::now_v7(), Vec::new()).with_site_admin(true);
            let mut builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
                .with_viewer(Some(owner))
                .with_record_published(Some("is_public".to_string()));
            if let Some(tenant) = tenant {
                builder = builder.with_tenant(tenant);
            }
            builder.build(1, 10)
        };
        assert!(build(None).contains("is_public"));
        assert!(!build(Some(Uuid::now_v7())).contains("is_public"));
    }

    #[test]
    fn record_gather_always_published_emits_no_predicate() {
        use crate::tap::UserContext;
        let def = QueryDefinition {
            base_table: "notes".to_string(),
            stage_aware: false,
            record_type: Some("note".to_string()),
            ..Default::default()
        };
        // No published column declared ⇒ always-published ⇒ no predicate.
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_viewer(Some(UserContext::anonymous()))
            .with_record_published(None)
            .build(1, 10);
        assert_eq!(sql, "SELECT \"notes\".* FROM \"notes\" LIMIT 10 OFFSET 0");
    }

    #[test]
    fn simple_query_build() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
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
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(sql.contains("FROM \"item\""));
        assert!(sql.contains("stage_id"));
        assert!(sql.contains("LIMIT 10"));
        assert!(sql.contains("ORDER BY"));
    }

    #[test]
    fn count_query_build() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build_count();

        assert!(sql.contains("COUNT(*)"));
        assert!(sql.contains("FROM \"item\""));
        assert!(!sql.contains("LIMIT"));
    }

    #[test]
    fn jsonb_field_query() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            fields: vec![QueryField {
                field_name: "fields.body".to_string(),
                table_alias: None,
                label: Some("body".to_string()),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(sql.contains("fields->>'body'"));
    }

    #[test]
    fn category_descendants_cte() {
        let tag_id = uuid::Uuid::nil();
        let cte = CategoryHierarchyQuery::descendants_cte(tag_id);

        assert!(cte.contains("WITH RECURSIVE"));
        assert!(cte.contains("tag_descendants"));
        assert!(cte.contains("item_tag_parent"));
    }

    #[test]
    fn a_keyset_window_has_the_cursor_and_the_order_and_no_offset() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            // A display sort is not the keyset's order.
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "title".to_string(),
                direction: crate::gather::types::SortDirection::Desc,
                nulls: None,
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let after = Uuid::now_v7();

        let first = builder.build_keyset_window(None, 1000);
        assert!(!first.to_uppercase().contains("OFFSET"), "{first}");
        assert!(first.contains("LIMIT 1000"), "{first}");
        assert!(first.contains("ORDER BY \"item\".\"id\" ASC"), "{first}");
        assert!(!first.contains("\"item\".\"id\" >"), "{first}");
        assert!(!first.contains("title"), "the display sort leaked: {first}");

        let next = builder.build_keyset_window(Some(after), 1000);
        assert!(!next.to_uppercase().contains("OFFSET"), "{next}");
        assert!(
            next.contains(&format!("\"item\".\"id\" > '{after}'")),
            "{next}"
        );
        assert!(next.contains("ORDER BY \"item\".\"id\" ASC"), "{next}");
    }

    #[test]
    fn a_keyset_window_keeps_the_tenant_and_the_translation_overlay() {
        let tenant = Uuid::now_v7();
        let def = QueryDefinition {
            base_table: "item".to_string(),
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID)
            .with_tenant(tenant)
            .with_language(Some("fr".to_string()))
            .build_keyset_window(None, 10);
        assert!(
            sql.contains(&format!("\"item\".\"tenant_id\" = '{tenant}'")),
            "{sql}"
        );
        assert!(sql.contains(r#"AS "_tr" ON"#), "{sql}");
        assert!(!sql.to_uppercase().contains("OFFSET"), "{sql}");
    }

    #[test]
    fn pagination_offset() {
        let def = QueryDefinition::default();
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);

        let sql_page1 = builder.build(1, 10);
        assert!(sql_page1.contains("OFFSET 0"));

        let def2 = QueryDefinition::default();
        let builder2 = GatherQueryBuilder::new(def2, LIVE_STAGE_ID);
        let sql_page2 = builder2.build(2, 10);
        assert!(sql_page2.contains("OFFSET 10"));
    }

    #[test]
    fn filter_operators() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "title".to_string(),
                operator: FilterOperator::Contains,
                value: FilterValue::String("rust".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(sql.contains("LIKE"));
        assert!(sql.contains("%rust%"));
    }

    /// The `SemanticSimilarity` arm is the no-match safety net: it is only
    /// reached when the GatherService pre-pass could not produce an id-set
    /// (pgvector unavailable / no provider / embedding failure / zero matches).
    /// It must restrict results, never widen them.
    #[test]
    fn semantic_similarity_builds_false_safety_net() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "id".to_string(),
                operator: FilterOperator::SemanticSimilarity,
                value: FilterValue::String("a query that was never embedded".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // No-match: the WHERE clause carries a FALSE predicate.
        assert!(sql.contains("FALSE"), "semantic stub must restrict: {sql}");
    }

    /// The id-set predicate the semantic pre-pass rewrites into: an `In` filter
    /// on the `uuid`-typed `id` column whose values are explicit `Uuid`s. This
    /// must emit an `IN (...)` clause with the ids bound as `uuid` (not text),
    /// so it matches the `id` column at runtime.
    #[test]
    fn in_filter_on_id_with_uuids_builds_in_clause() {
        let a = uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        let b = uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();

        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "id".to_string(),
                operator: FilterOperator::In,
                value: FilterValue::List(vec![FilterValue::Uuid(a), FilterValue::Uuid(b)]),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(sql.contains("IN ("), "expected an IN clause: {sql}");
        assert!(
            sql.contains("11111111-1111-1111-1111-111111111111"),
            "first id missing: {sql}"
        );
        assert!(
            sql.contains("22222222-2222-2222-2222-222222222222"),
            "second id missing: {sql}"
        );
    }

    #[test]
    fn stage_aware_false_omits_stage_filter() {
        let def = QueryDefinition {
            base_table: "users".to_string(),
            stage_aware: false,
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 20);

        assert!(sql.contains("FROM \"users\""));
        assert!(
            !sql.contains("stage_id"),
            "stage_id should not appear when stage_aware=false"
        );
        assert!(sql.contains("LIMIT 20"));
    }

    #[test]
    fn stage_aware_false_count_omits_stage_filter() {
        let def = QueryDefinition {
            base_table: "users".to_string(),
            stage_aware: false,
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build_count();

        assert!(sql.contains("COUNT(*)"));
        assert!(sql.contains("FROM \"users\""));
        assert!(
            !sql.contains("stage_id"),
            "stage_id should not appear in count when stage_aware=false"
        );
    }

    #[test]
    fn stage_aware_default_true() {
        let def = QueryDefinition::default();
        assert!(def.stage_aware, "stage_aware should default to true");

        let builder = GatherQueryBuilder::new(def, Uuid::now_v7());
        let sql = builder.build(1, 10);
        assert!(
            sql.contains("stage_id"),
            "stage_id should appear when stage_aware=true (default)"
        );
    }

    #[test]
    fn stage_aware_false_deserializes_from_json() {
        let json = r#"{"base_table": "users", "stage_aware": false}"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert!(!def.stage_aware);
        assert_eq!(def.base_table, "users");
    }

    #[test]
    fn stage_aware_missing_defaults_true() {
        let json = r#"{"base_table": "item"}"#;
        let def: QueryDefinition = serde_json::from_str(json).unwrap();
        assert!(
            def.stage_aware,
            "stage_aware should default to true when not in JSON"
        );
    }

    #[test]
    fn stage_overlay_single_stage_uses_equals() {
        let def = QueryDefinition::default();
        let builder = GatherQueryBuilder::new_with_stages(def, vec![LIVE_STAGE_ID]);
        let sql = builder.build(1, 10);

        // Single stage should use =
        let live_str = LIVE_STAGE_ID.to_string();
        assert!(
            sql.contains(&format!("\"stage_id\" = '{live_str}'")),
            "single stage should use =: {sql}"
        );
        assert!(!sql.contains("IN"), "single stage should not use IN: {sql}");
    }

    #[test]
    fn stage_overlay_multiple_stages_uses_in() {
        let def = QueryDefinition::default();
        let stage_a = Uuid::now_v7();
        let stage_b = Uuid::now_v7();
        let stages = vec![stage_a, stage_b, LIVE_STAGE_ID];
        let builder = GatherQueryBuilder::new_with_stages(def, stages);
        let sql = builder.build(1, 10);

        // Multiple stages should use IN
        assert!(
            sql.contains("IN"),
            "multiple stages should use IN clause: {sql}"
        );
        assert!(
            sql.contains(&stage_a.to_string()),
            "should contain stage_a: {sql}"
        );
        assert!(
            sql.contains(&stage_b.to_string()),
            "should contain stage_b: {sql}"
        );
        assert!(
            sql.contains(&LIVE_STAGE_ID.to_string()),
            "should contain live: {sql}"
        );
    }

    #[test]
    fn stage_overlay_count_uses_in() {
        let def = QueryDefinition::default();
        let stage_a = Uuid::now_v7();
        let stages = vec![stage_a, LIVE_STAGE_ID];
        let builder = GatherQueryBuilder::new_with_stages(def, stages);
        let sql = builder.build_count();

        assert!(
            sql.contains("IN"),
            "count with multiple stages should use IN: {sql}"
        );
        assert!(
            sql.contains(&stage_a.to_string()),
            "count should contain stage_a: {sql}"
        );
        assert!(
            sql.contains(&LIVE_STAGE_ID.to_string()),
            "count should contain live: {sql}"
        );
    }

    #[test]
    fn full_text_search_filter() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "search_vector".to_string(),
                operator: FilterOperator::FullTextSearch,
                value: FilterValue::String("rust programming".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(
            sql.contains("search_vector @@ to_tsquery"),
            "should contain tsvector search: {sql}"
        );
        // Parameterized: value appears as 'rust & programming' after Expr::cust_with_values
        assert!(
            sql.contains("rust & programming"),
            "should AND terms: {sql}"
        );
    }

    #[test]
    fn full_text_search_empty_value_skipped() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "search_vector".to_string(),
                operator: FilterOperator::FullTextSearch,
                value: FilterValue::String("".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(
            !sql.contains("search_vector"),
            "empty search should be skipped: {sql}"
        );
    }

    #[test]
    fn full_text_search_sanitizes_special_chars() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "search_vector".to_string(),
                operator: FilterOperator::FullTextSearch,
                value: FilterValue::String("rust's | ! & (test)".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // Special chars should be stripped, only words remain
        assert!(
            sql.contains("search_vector @@ to_tsquery"),
            "should contain search: {sql}"
        );
        assert!(!sql.contains("|"), "pipe should be stripped: {sql}");
        assert!(!sql.contains("!"), "bang should be stripped: {sql}");
    }

    #[test]
    fn full_text_search_operator_serialization() {
        let op = FilterOperator::FullTextSearch;
        let json = serde_json::to_string(&op).unwrap();
        assert_eq!(json, "\"full_text_search\"");
        let parsed: FilterOperator = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, FilterOperator::FullTextSearch);
    }

    // SECURITY REGRESSION TEST — Story 27.2: LIKE wildcards in user input escaped
    #[test]
    fn like_wildcards_escaped() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "title".to_string(),
                operator: FilterOperator::Contains,
                value: FilterValue::String("100%_done".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };

        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // SeaQuery renders with E prefix and double-backslash escaping
        assert!(
            sql.contains("100\\\\%\\\\_done") || sql.contains("100\\%\\_done"),
            "LIKE wildcards should be escaped: {sql}"
        );
        // The important thing: literal % and _ are escaped, not used as wildcards
        assert!(
            !sql.contains("%100%_done%"),
            "raw wildcard chars should NOT appear unescaped: {sql}"
        );
    }

    #[test]
    fn escape_like_wildcards_function() {
        assert_eq!(super::escape_like_wildcards("hello"), "hello");
        assert_eq!(super::escape_like_wildcards("100%"), "100\\%");
        assert_eq!(super::escape_like_wildcards("a_b"), "a\\_b");
        assert_eq!(super::escape_like_wildcards("a\\b"), "a\\\\b");
    }

    #[test]
    fn stage_overlay_not_applied_when_not_stage_aware() {
        let def = QueryDefinition {
            base_table: "users".to_string(),
            stage_aware: false,
            ..Default::default()
        };
        let stages = vec![Uuid::now_v7(), LIVE_STAGE_ID];
        let builder = GatherQueryBuilder::new_with_stages(def, stages);
        let sql = builder.build(1, 10);

        assert!(
            !sql.contains("stage_id"),
            "stage_aware=false should skip stage filter even with overlay: {sql}"
        );
    }

    // ── Security regression tests (Story 27.2 — SQL Injection) ──
    // Note: is_safe_identifier() is tested in handlers::tests

    // SECURITY REGRESSION TEST — Story 27.2: JSONB path injection neutralized to NULL
    #[test]
    fn jsonb_path_injection_returns_null() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            fields: vec![QueryField {
                field_name: "fields.body'; DROP TABLE item; --".to_string(),
                table_alias: None,
                label: Some("injected".to_string()),
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // The unsafe path is neutralized to a bare NULL expression.
        // Check that no JSONB extraction operator appears with the injection payload.
        assert!(
            sql.contains("NULL AS"),
            "unsafe path should produce NULL alias expression: {sql}"
        );
        assert!(
            !sql.contains("->>"),
            "should not generate JSONB extraction for unsafe path: {sql}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: nested JSONB path injection neutralized
    #[test]
    fn jsonb_nested_path_injection_returns_null() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            fields: vec![QueryField {
                field_name: "fields.meta.source'; DROP TABLE item;--".to_string(),
                table_alias: None,
                label: Some("injected".to_string()),
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // Nested path with injection should also be neutralized to NULL.
        assert!(
            sql.contains("NULL AS"),
            "unsafe nested path should produce NULL alias expression: {sql}"
        );
        assert!(
            !sql.contains("->>"),
            "should not generate JSONB extraction for unsafe nested path: {sql}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: unsafe table name neutralized to NULL
    #[test]
    fn jsonb_table_injection_returns_null() {
        // When base_table contains injection, jsonb_extract_expr returns NULL.
        // SeaQuery safely quotes the base_table in FROM via Alias::new(),
        // so it appears as a quoted identifier (harmless at SQL level).
        let def = QueryDefinition {
            base_table: "item; DROP TABLE users".to_string(),
            fields: vec![QueryField {
                field_name: "fields.body".to_string(),
                table_alias: None,
                label: Some("body".to_string()),
            }],
            stage_aware: false,
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // JSONB expression neutralized to NULL (not the raw interpolation).
        // The unsafe table name should not appear before a JSONB operator.
        assert!(
            sql.contains("NULL AS"),
            "unsafe base table should yield NULL expression: {sql}"
        );
        assert!(
            !sql.contains(".fields->>"),
            "should not interpolate unsafe table into JSONB expression: {sql}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: category UUID values parameterized
    #[test]
    fn category_filter_uses_parameterized_values() {
        let tag_id = uuid::Uuid::nil();
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.category".to_string(),
                operator: FilterOperator::HasTag,
                value: FilterValue::Uuid(tag_id),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // UUID should appear as a value, not injected via format!.
        // The expression uses JSONB array containment (@>) rather than ->>/IN,
        // so it correctly handles multi-value (array-stored) tag fields.
        assert!(
            sql.contains("@>"),
            "should use JSONB containment for category field: {sql}"
        );
        assert!(
            sql.contains(&tag_id.to_string()),
            "should contain UUID value: {sql}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: category field injection neutralized to NULL
    #[test]
    fn category_filter_field_injection_blocked() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.cat' OR '1'='1".to_string(),
                operator: FilterOperator::HasTag,
                value: FilterValue::Uuid(uuid::Uuid::nil()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // Injection payload should be neutralized to FALSE (field validation failed),
        // not executed. The new containment-based filter returns FALSE on validation failure.
        assert!(
            sql.contains("FALSE"),
            "unsafe field should produce FALSE expression: {sql}"
        );
        assert!(
            !sql.contains("'1'='1'"),
            "SQL injection payload should not appear in output: {sql}"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.2: FTS with unsafe table returns FALSE
    #[test]
    fn fts_unsafe_base_table_returns_false() {
        // When base_table contains injection, FTS filter returns FALSE.
        // SeaQuery safely quotes the base_table in FROM via Alias::new().
        let def = QueryDefinition {
            base_table: "item; DROP TABLE users".to_string(),
            stage_aware: false,
            filters: vec![QueryFilter {
                table_alias: None,
                field: "search_vector".to_string(),
                operator: FilterOperator::FullTextSearch,
                value: FilterValue::String("test".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // FTS expression neutralized to FALSE (not interpolated into search_vector).
        // The WHERE clause should contain FALSE, and no @@ operator should appear.
        assert!(
            sql.contains("FALSE"),
            "should return FALSE for unsafe base table: {sql}"
        );
        assert!(
            !sql.contains("@@"),
            "should not generate FTS operator for unsafe base table: {sql}"
        );
    }

    /// ORDER BY extracts jsonb, not text. The operator is the whole bug: `->>`
    /// hands PostgreSQL a string and a numeric field sorts 0, 10, 100, ... 20.
    #[test]
    fn a_fields_sort_orders_by_jsonb_not_text() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "fields.weight".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);

        assert!(
            sql.contains("item.fields->'weight'"),
            "ORDER BY must extract jsonb: {sql}"
        );
        assert!(
            !sql.contains("item.fields->>'weight'"),
            "text extraction in ORDER BY is what sorted numbers as strings: {sql}"
        );
    }

    /// A nested path is jsonb all the way down, where the text version turned
    /// only the last hop into text.
    #[test]
    fn a_nested_fields_sort_is_jsonb_at_every_hop() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "fields.meta.order".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);

        assert!(
            sql.contains(
                "COALESCE((item.fields->'meta')->'order'->'value', (item.fields->'meta')->'order')"
            ),
            "nested ORDER BY must stay jsonb throughout: {sql}"
        );
        assert!(!sql.contains("->>'order'"), "{sql}");
    }

    /// Filters still read text. Only ORDER BY changed, because only ORDER BY
    /// compares — a `LIKE` or an equality against a string wants the text form.
    #[test]
    fn a_fields_filter_still_extracts_text() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.city".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::String("Milano".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);

        assert!(
            sql.contains("item.fields->>'city'"),
            "a filter must keep reading text: {sql}"
        );
    }

    /// The nulls branch is unchanged, and still names where a missing value goes.
    #[test]
    fn nulls_ordering_survives_the_jsonb_sort() {
        for (nulls, expected) in [
            (NullsOrder::First, "NULLS FIRST"),
            (NullsOrder::Last, "NULLS LAST"),
        ] {
            let def = QueryDefinition {
                base_table: "item".to_string(),
                sorts: vec![QuerySort {
                    as_listed: false,
                    table_alias: None,
                    field: "fields.weight".to_string(),
                    direction: SortDirection::Asc,
                    nulls: Some(nulls),
                }],
                ..Default::default()
            };
            let sql = GatherQueryBuilder::new(def, LIVE_STAGE_ID).build(1, 10);
            assert!(sql.contains(expected), "expected {expected} in: {sql}");
            assert!(sql.contains("item.fields->'weight'"), "{sql}");
        }
    }

    // SECURITY REGRESSION TEST — Story 27.2: sort field injection neutralized to NULL
    #[test]
    fn sort_field_injection_returns_null() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "fields.x'; DROP TABLE item;--".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        // Sort expression should be neutralized to NULL ORDER BY, not raw injection.
        assert!(
            !sql.contains("->"),
            "should not generate JSONB extraction for unsafe sort field: {sql}"
        );
        assert!(
            sql.contains("NULL"),
            "unsafe sort field should produce NULL expression: {sql}"
        );
    }

    // PF-4.1 Task 1: relevance ordering for unsorted semantic gathers.
    #[test]
    fn relevance_order_emitted_when_no_explicit_sort() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let def = QueryDefinition {
            base_table: "item".to_string(),
            relevance_order: Some(vec![a, b]),
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(
            sql.contains("array_position(ARRAY["),
            "unsorted semantic gather should order by relevance: {sql}"
        );
        // The ranked ids appear in order inside the ARRAY literal, and the
        // ordering keys off the item id column.
        assert!(sql.contains(&format!("'{a}'")) && sql.contains(&format!("'{b}'")));
        assert!(sql.contains("\"item\".\"id\""), "{sql}");
    }

    /// B540: an "as listed" sort orders by the id filter's values, in their
    /// order, and with no ids to place falls back to the id so the order
    /// stays total.
    #[test]
    fn an_as_listed_sort_orders_by_the_id_filter_values() {
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let sort = QuerySort {
            as_listed: true,
            field: "id".to_string(),
            direction: SortDirection::Asc,
            nulls: None,
            table_alias: None,
        };
        let listed = |value: FilterValue| QueryDefinition {
            base_table: "item".to_string(),
            filters: vec![QueryFilter {
                field: "id".to_string(),
                operator: FilterOperator::In,
                value,
                table_alias: None,
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            sorts: vec![sort.clone()],
            ..Default::default()
        };
        let sql = GatherQueryBuilder::new(
            listed(FilterValue::List(vec![
                FilterValue::Uuid(c),
                FilterValue::Uuid(a),
                FilterValue::Uuid(b),
            ])),
            LIVE_STAGE_ID,
        )
        .build(1, 10);
        let order = sql.split("ORDER BY").nth(1).unwrap_or_default();
        assert!(
            order.contains(&format!(
                "array_position(ARRAY['{c}', '{a}', '{b}']::uuid[]"
            )),
            "{sql}"
        );

        // An unanswered contextual list constrains nothing: ordered by id.
        let sql =
            GatherQueryBuilder::new(listed(FilterValue::Null(())), LIVE_STAGE_ID).build(1, 10);
        let order = sql.split("ORDER BY").nth(1).unwrap_or_default();
        assert!(!order.contains("array_position"), "{sql}");
        assert!(order.contains("\"item\".\"id\" ASC"), "{sql}");
    }

    // PF-4.1 Task 1: an explicit gather sort overrides relevance ordering.
    #[test]
    fn explicit_sort_overrides_relevance_order() {
        let a = Uuid::now_v7();
        let def = QueryDefinition {
            base_table: "item".to_string(),
            relevance_order: Some(vec![a]),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "created".to_string(),
                direction: SortDirection::Desc,
                nulls: None,
            }],
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(
            !sql.contains("array_position"),
            "explicit sort must win over relevance order: {sql}"
        );
        assert!(
            sql.contains("ORDER BY") && sql.contains("created"),
            "explicit sort should drive ORDER BY: {sql}"
        );
    }

    /// Helper: render a SimpleExpr to SQL string via a dummy SELECT.
    fn expr_to_sql(expr: SimpleExpr) -> String {
        let mut q = Query::select();
        q.expr(expr);
        q.to_string(PostgresQueryBuilder)
    }

    // SECURITY REGRESSION TEST — Story 27.2: descendants expression injection returns FALSE
    #[test]
    fn descendants_expr_injection_returns_false() {
        let result = CategoryHierarchyQuery::in_descendants_expr("cat'; DROP TABLE item;--");
        let sql = expr_to_sql(result);
        assert!(
            sql.contains("FALSE"),
            "unsafe field path should produce FALSE: {sql}"
        );
        assert!(
            !sql.contains("fields"),
            "should not generate JSONB extraction for unsafe path: {sql}"
        );
    }

    #[test]
    fn descendants_expr_valid_path() {
        let result = CategoryHierarchyQuery::in_descendants_expr("category");
        let sql = expr_to_sql(result);
        assert!(sql.contains("category"), "should contain field path: {sql}");
        assert!(
            sql.contains("tag_descendants"),
            "should reference descendants CTE: {sql}"
        );
    }

    // ── Translation overlay tests ────────────────────────────────────

    #[test]
    fn translation_join_absent_without_language() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let builder = GatherQueryBuilder::new(def, LIVE_STAGE_ID);
        let sql = builder.build(1, 10);

        assert!(
            !sql.contains("_tr"),
            "no language → no translation JOIN: {sql}"
        );
        assert!(!sql.contains("_tr"), "no language → no _tr alias: {sql}");
    }

    #[test]
    fn translation_join_present_with_language() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let builder =
            GatherQueryBuilder::new(def, LIVE_STAGE_ID).with_language(Some("fr".to_string()));
        let sql = builder.build(1, 10);

        assert!(
            sql.contains(r#"WHERE "kind" = 8 AND "status" = 1) AS "_tr" ON"#),
            "language set → should JOIN the published translations: {sql}"
        );
        assert!(
            sql.contains("\"_tr\""),
            "translation table should be aliased as _tr: {sql}"
        );
        assert!(
            sql.contains("'fr'"),
            "JOIN should filter on language 'fr': {sql}"
        );
    }

    #[test]
    fn translation_coalesce_title_and_fields() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let builder =
            GatherQueryBuilder::new(def, LIVE_STAGE_ID).with_language(Some("de".to_string()));
        let sql = builder.build(1, 10);

        assert!(
            sql.contains("COALESCE(\"_tr\".\"title\", \"item\".\"title\") AS \"title\""),
            "should COALESCE title: {sql}"
        );
        assert!(
            sql.contains("COALESCE(\"item\".\"fields\" || \"_tr\".\"fields\", \"item\".\"fields\") AS \"fields\""),
            "fields merge must put the translation on the right of `||` so its \
             keys win on collision (Postgres `a || b` lets `b` win): {sql}"
        );
    }

    #[test]
    fn translation_join_skipped_for_non_item_table() {
        let def = QueryDefinition {
            base_table: "users".to_string(),
            stage_aware: false,
            ..Default::default()
        };
        let builder =
            GatherQueryBuilder::new(def, LIVE_STAGE_ID).with_language(Some("fr".to_string()));
        let sql = builder.build(1, 10);

        assert!(
            !sql.contains("_tr"),
            "non-item table should not JOIN translations: {sql}"
        );
        assert!(
            !sql.contains("COALESCE"),
            "non-item table should not have COALESCE: {sql}"
        );
    }

    #[test]
    fn translation_count_query_no_join() {
        let def = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let builder =
            GatherQueryBuilder::new(def, LIVE_STAGE_ID).with_language(Some("fr".to_string()));
        let sql = builder.build_count();

        // COUNT query should NOT include translation JOIN (cardinality unchanged)
        assert!(
            !sql.contains("_tr"),
            "count query should not JOIN translations: {sql}"
        );
    }

    #[test]
    fn translation_with_language_none_same_as_no_language() {
        let def1 = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let builder1 = GatherQueryBuilder::new(def1, LIVE_STAGE_ID).with_language(None);
        let sql1 = builder1.build(1, 10);

        let def2 = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
            ..Default::default()
        };
        let builder2 = GatherQueryBuilder::new(def2, LIVE_STAGE_ID);
        let sql2 = builder2.build(1, 10);

        assert_eq!(
            sql1, sql2,
            "with_language(None) should produce identical SQL"
        );
    }

    /// A gather that projects the whole `fields` column, read in a stage,
    /// returns the stage's pending fields over Live's, as a path into them
    /// and `SELECT *` do; on Live the column is read as it is.
    #[test]
    fn an_explicit_fields_projection_in_a_stage_reads_the_pending_revision() {
        let stage = Uuid::now_v7();
        let def = || QueryDefinition {
            base_table: "item".to_string(),
            fields: vec![
                QueryField {
                    field_name: "id".to_string(),
                    table_alias: None,
                    label: None,
                },
                QueryField {
                    field_name: "fields".to_string(),
                    table_alias: None,
                    label: None,
                },
            ],
            stage_aware: true,
            ..Default::default()
        };
        let staged =
            GatherQueryBuilder::new_with_stages(def(), vec![stage, LIVE_STAGE_ID]).build(1, 10);
        assert!(
            staged.contains("COALESCE(\"_sr\".\"fields\", \"item\".\"fields\") AS \"fields\""),
            "{staged}"
        );
        let live = GatherQueryBuilder::new(def(), LIVE_STAGE_ID).build(1, 10);
        assert!(!live.contains("_sr"), "{live}");
        assert!(live.contains("\"item\".\"fields\""), "{live}");
    }
}
