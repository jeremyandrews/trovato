//! Gather access enforcement — pure helpers and tuning constants (Story 3.4).
//!
//! The gather read path streams **projected `row_to_json` rows**, not hydrated
//! `Item` structs, so it cannot drop the shared [`ItemService`] seam
//! ([`filter_page_for_view`]) in mechanically. This module bridges the gap:
//!
//! - [`access_item_from_row`] reconstructs the *access-relevant* slice of an
//!   `Item` (id / type / status / author_id / stage_id / kind) from a projected row so
//!   the authoritative post-fetch `check_access` pass can run on candidates. It reads
//!   only the columns the query builder projects under the reserved names of
//!   [`ACCESS_COLUMNS`], which no field of a gather can take.
//! - [`field_projection_map`] maps a gather's explicit `fields.*` projections
//!   back to the item field name the field-access decision is keyed on, so
//!   restricted fields can be dropped from the projected columns, and
//!   [`whole_fields_projection_keys`] finds a projection of the whole `fields`
//!   column, which is filtered key by key like a `SELECT item.*` row.
//! - The tuning constants back the D-26 over-fetch/geometric-backfill loop
//!   (`GatherService::execute_definition_with_stages`).
//!
//! [`ItemService`]: crate::content::ItemService
//! [`filter_page_for_view`]: crate::content::ItemService::filter_page_for_view

use crate::access::ViewerFacts;
use crate::access::sql::{SiteRule, id_list, site_rule_sql};
use crate::content::translation::WORDS;
use crate::gather::types::{GatherQuery, QueryField};
use crate::models::Item;
use crate::models::stage::{LIVE_STAGE_ID, Stage, StageVisibility};
use crate::tap::UserContext;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// The prefix of every column the kernel adds to an item gather's rows. It
/// belongs to the kernel: an item gather with an output key that starts with
/// it is refused when saved and when run.
pub(crate) const RESERVED_PREFIX: &str = "_access_";

/// The base item's id, in every item gather row (see [`ACCESS_COLUMNS`]).
pub(crate) const ACCESS_ID_COLUMN: &str = "_access_id";
/// The base item's type.
const ACCESS_TYPE_COLUMN: &str = "_access_type";
/// The base item's status.
const ACCESS_STATUS_COLUMN: &str = "_access_status";
/// The base item's author.
const ACCESS_AUTHOR_COLUMN: &str = "_access_author_id";
/// The base item's stage.
const ACCESS_STAGE_COLUMN: &str = "_access_stage_id";
/// The base item's kind code (`item.kind`), which the access rule's Kind
/// step reads.
const ACCESS_KIND_COLUMN: &str = "_access_kind";

/// The columns of the base item every item gather row carries for the access
/// pass: each reserved name, and the `item` column it holds. They are
/// projected whatever else the gather selects, after the gather's own fields,
/// and they are all the access check, the page scan, the page anchor lookup,
/// the field decisions and the export read. So a field of the gather called
/// `author_id` (by its label, its `fields.` path or a joined table's column)
/// is only a value it shows. Removed from every row before the row is
/// returned ([`strip_reserved_columns`]).
pub(crate) const ACCESS_COLUMNS: [(&str, &str); 6] = [
    (ACCESS_ID_COLUMN, "id"),
    (ACCESS_TYPE_COLUMN, "type"),
    (ACCESS_STATUS_COLUMN, "status"),
    (ACCESS_AUTHOR_COLUMN, "author_id"),
    (ACCESS_STAGE_COLUMN, "stage_id"),
    (ACCESS_KIND_COLUMN, "kind"),
];

/// The column an item row carries the fields `tap_item_access` plugins
/// declared in, when any are declared (B411): the declared keys of the
/// fields the row shows (a stage's pending revision included), or null for
/// a type with none declared. The access pass reads it into the rebuilt
/// item; it is removed from every row before the row is returned.
pub(crate) const ACCESS_FIELDS_COLUMN: &str = "_access_fields";

/// Tuning for the D-26 over-fetch / geometric-backfill loop.
///
/// These were `LazyLock` statics reading the environment on first use, which made
/// them un-steerable from a test without mutating a process-global — and once
/// resolved, un-steerable at all for the life of the process, so no two gather
/// tests could exercise different bounds. Resolved once by `Config::from_env` and
/// carried on `GatherService`, they are ordinary inputs.
///
/// Every field is required to be positive: a zero fetch factor cannot return a
/// row, a zero scan or round cap cannot terminate usefully, so a non-positive
/// configured value falls back to the documented default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatherAccessConfig {
    /// Initial over-fetch window multiplier: the first backfill round fetches
    /// `page_size × fetch_factor` candidates. `GATHER_ACCESS_FETCH_FACTOR`,
    /// default 2.
    pub fetch_factor: u32,

    /// Hard cap on candidate rows examined by the over-fetch loop for one page —
    /// the deliberate request-amplification/DoS bound (D-26).
    /// `GATHER_ACCESS_MAX_SCAN`, default 1000.
    pub max_scan: u32,

    /// Hard cap on backfill rounds (a second termination guard alongside the
    /// scan cap). `GATHER_ACCESS_MAX_ROUNDS`, default 6.
    pub max_backfill_rounds: u32,

    /// Upper bound on the pgvector semantic candidate pool once access filtering
    /// is active — raised from the historical top-100 so restricted viewers are
    /// not starved, but bounded (exact cosine cost grows with the pool).
    /// `GATHER_SEMANTIC_SEARCH_MAX`, default 500.
    pub semantic_search_max: u32,
}

impl Default for GatherAccessConfig {
    fn default() -> Self {
        Self {
            fetch_factor: 2,
            max_scan: 1000,
            max_backfill_rounds: 6,
            semantic_search_max: 500,
        }
    }
}

impl GatherAccessConfig {
    /// Resolve the tuning from a settings lookup, as documented per field.
    pub(crate) fn from_lookup(lookup: crate::config::Lookup<'_>) -> Self {
        let defaults = Self::default();
        Self {
            fetch_factor: crate::config::parse_positive_or(
                lookup,
                "GATHER_ACCESS_FETCH_FACTOR",
                defaults.fetch_factor,
            ),
            max_scan: crate::config::parse_positive_or(
                lookup,
                "GATHER_ACCESS_MAX_SCAN",
                defaults.max_scan,
            ),
            max_backfill_rounds: crate::config::parse_positive_or(
                lookup,
                "GATHER_ACCESS_MAX_ROUNDS",
                defaults.max_backfill_rounds,
            ),
            semantic_search_max: crate::config::parse_positive_or(
                lookup,
                "GATHER_SEMANTIC_SEARCH_MAX",
                defaults.semantic_search_max,
            ),
        }
    }
}

/// Why a viewer may not run a gather (see [`authorize_gather`]).
///
/// Distinguishes the anonymous visitor, whom an HTML path sends to log in,
/// from the signed-in one, who is refused outright, as `require_permission`
/// does for every other gated page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatherDenied {
    /// No one is signed in, and the anonymous role lacks the permission.
    Anonymous {
        /// The permission the gather requires.
        permission: String,
    },
    /// The signed-in viewer lacks the permission.
    Forbidden {
        /// The permission the gather requires.
        permission: String,
    },
}

impl GatherDenied {
    /// The permission the viewer lacked.
    pub fn permission(&self) -> &str {
        match self {
            Self::Anonymous { permission } | Self::Forbidden { permission } => permission,
        }
    }
}

impl std::fmt::Display for GatherDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Permission required: {}", self.permission())
    }
}

impl std::error::Error for GatherDenied {}

/// Whether `viewer` may run the registered gather `query`.
///
/// The one gate every path that serves a gather calls before it runs the
/// query: its page, its route aliases, its feed, the JSON API, the query
/// listing, the MCP tool, and menu drawing. The permission is
/// [`GatherQuery::required_permission`]; an administrator holds every
/// permission, and an anonymous visitor holds whatever the anonymous role
/// grants. It is a gate in front of the query, not a row filter: item access
/// still decides which rows of an allowed gather the viewer sees.
///
/// A gather over an admin entity table also needs that table's own
/// permission, whatever it declares, so a viewer refused when the gather runs
/// is refused here first, with a 403 rather than a failed page.
pub fn authorize_gather(viewer: &UserContext, query: &GatherQuery) -> Result<(), GatherDenied> {
    let entity = super::types::gather_entity_table(&query.definition).map(|e| e.permission_here());
    for permission in query.required_permission().into_iter().chain(entity) {
        if !viewer.can(permission) {
            return Err(denied(viewer, permission));
        }
    }
    Ok(())
}

/// The refusal for `viewer`, who lacks `permission`: [`GatherDenied::Anonymous`]
/// when no one is signed in, [`GatherDenied::Forbidden`] otherwise.
pub(crate) fn denied(viewer: &UserContext, permission: &str) -> GatherDenied {
    let permission = permission.to_string();
    if viewer.authenticated {
        GatherDenied::Forbidden { permission }
    } else {
        GatherDenied::Anonymous { permission }
    }
}

fn parse_uuid(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<Uuid> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())
}

/// How a wired item gather's page is read (B507).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PagePath {
    /// One count and one page query: the query's own predicate admits exactly
    /// the rows `check_access` would. The site rule goes into that predicate;
    /// `None` for an administrator, who sees every row.
    Sql(Option<SiteRule>),
    /// The access scan: a plugin votes and its vote could change what this
    /// viewer is shown ([`votes_count`]), a stage the read names has a rule
    /// the predicate does not hold, or the gather lists media items to a
    /// viewer who does not see them all.
    Scan,
}

/// Whether a `tap_item_access` vote could change what `viewer` is shown in an
/// item gather. `published_only` says whether the scan reads published
/// content alone for them, as the scan itself decides it
/// (`GatherQueryBuilder::scan_reads_published_only`).
///
/// It could not for an anonymous viewer who holds `access content` and whose
/// scan reads published content alone: a group rule decides a governed item
/// before the plugins are asked, the published fast path allows every other
/// published one before they are, and no draft is a candidate. For everyone
/// else it could: without `access content` a viewer sees the published items
/// a plugin grants, and where a draft is a candidate a vote shows or hides it.
pub(crate) fn votes_count(viewer: &UserContext, published_only: bool) -> bool {
    viewer.authenticated
        || !published_only
        || !crate::access::decide::has_permission(
            &ViewerFacts::of(viewer),
            crate::access::decide::ACCESS_CONTENT,
        )
}

/// The kinds a gather lists beside or in place of content that have a rule of
/// their own, which its SQL cannot always decide exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ListedKinds {
    /// Media items (BG15 part 4).
    pub(crate) media: bool,
    /// Menu link items (BG15 part 18).
    pub(crate) links: bool,
    /// Profile items (BG11 part 14), whose rule is exact in SQL.
    pub(crate) profiles: bool,
    /// Translation items (BG167).
    pub(crate) translations: bool,
    /// Comment items and nothing else: the comment rule reads the item each is
    /// on, which no SQL here does. A gather that lists another kind too keeps
    /// the SQL of that kind, which admits no comment.
    pub(crate) comments: bool,
}

impl ListedKinds {
    /// The kinds `definition` lists, read from its `kinds` names.
    pub(crate) fn of(definition: &crate::gather::types::QueryDefinition) -> Self {
        let lists = |kind: &str| definition.kinds.iter().any(|k| k == kind);
        Self {
            media: lists(crate::content::kind::MEDIA_KIND),
            links: lists(crate::content::kind::MENU_LINK_KIND),
            profiles: lists(crate::content::kind::PROFILE_KIND),
            translations: lists(crate::content::kind::TRANSLATION_KIND),
            comments: lists(crate::content::kind::COMMENT_KIND)
                && definition
                    .kinds
                    .iter()
                    .all(|k| k == crate::content::kind::COMMENT_KIND),
        }
    }

    /// Whether the SQL rule admits every row of these kinds the item check
    /// allows `viewer`: of media items when they see every one, of menu links when
    /// they may change the site's menus, and of profiles whoever asks. It admits no
    /// translation, which follows its original.
    fn exact_for(self, viewer: &UserContext) -> bool {
        if self == Self::default() {
            return true;
        }
        if self.comments {
            return false;
        }
        let facts = ViewerFacts::of(viewer);
        !self.translations
            && (!self.media || crate::access::media::sees_all_media(&facts))
            && (!self.links
                || crate::access::decide::has_permission(
                    &facts,
                    crate::services::site_menu::permission_here(),
                ))
    }
}

impl PagePath {
    /// The path for `viewer` reading `stages`, where `plugins_vote` says
    /// whether an active plugin implements `tap_item_access`,
    /// `published_only` whether the scan reads published content alone for
    /// this viewer (then a plugin's vote may not count: [`votes_count`]),
    /// `known` holds the stages that exist (not needed to read Live alone), and
    /// `lists` which kinds with a rule of their own it lists. The media rule's
    /// "used by an item the viewer may view" is exact in SQL only for a
    /// source on Live in no group ([`crate::access::sql::used_by_viewable_sql`]);
    /// the item check also counts a source a group or another stage opens, so
    /// a media listing is read by the scan unless the viewer sees every media
    /// item, where the media part is the kind alone. A listing of menu links is
    /// likewise read by the scan unless the viewer may change the site's menus
    /// ([`crate::access::sql::SiteRule::link_sql`]), and one of comments alone by
    /// the scan for everyone but an administrator. A listing of translations is
    /// read by the scan in the same way: what the viewer may do with each original
    /// is the item check's to say.
    ///
    /// The gather's item type cannot narrow `plugins_vote`: a manifest's
    /// `[access]` table names the fields a plugin reads per type, not the
    /// types it votes on.
    pub(crate) fn choose(
        plugins_vote: bool,
        published_only: bool,
        stage_aware: bool,
        lists: ListedKinds,
        viewer: &UserContext,
        stages: &[Uuid],
        known: &[Stage],
    ) -> Self {
        if plugins_vote && votes_count(viewer, published_only) {
            return Self::Scan;
        }
        if viewer.is_admin() {
            return Self::Sql(None);
        }
        if !lists.exact_for(viewer) {
            return Self::Scan;
        }
        if !stage_aware {
            return Self::Scan;
        }
        let mut internal = Vec::new();
        for id in stages.iter().filter(|id| **id != LIVE_STAGE_ID) {
            match known.iter().find(|s| s.id == *id).map(|s| s.visibility) {
                Some(StageVisibility::Internal) => internal.push(*id),
                Some(_) => {}
                None => return Self::Scan,
            }
        }
        // The stage step refuses an anonymous visitor before group rules are
        // asked, an order the group predicate does not carry.
        if !internal.is_empty() && !viewer.authenticated {
            return Self::Scan;
        }
        Self::Sql(Some(site_rule_sql(
            &ViewerFacts::of(viewer),
            "view",
            &internal,
            &id_list(&[viewer.id]),
        )))
    }
}

/// The item access decisions for one window of candidate rows, made as
/// `viewer` (operation `view`).
///
/// The one place a gather row's item access is decided. The page path
/// (`read_windows`) and the background export both build one per window and ask
/// it row by row, so an export cannot drift from what the page shows: the same
/// group facts, read once for the window, and the same authoritative
/// `check_access`. A row that could not be rebuilt (`None`) cannot be checked
/// and is denied.
pub(crate) struct ViewAccess<'a> {
    items: &'a crate::content::ItemService,
    viewer: &'a UserContext,
    groups: Option<crate::content::item_service::GroupPrefetch>,
    through: crate::content::item_service::ViewedThrough,
}

impl<'a> ViewAccess<'a> {
    /// Prepare the decisions for `candidates`. When group rules can apply to
    /// the viewer (`group_aware`) their facts are read once, here, on `conn`,
    /// and so are the items the comments among them are on.
    pub(crate) async fn prepare(
        items: &'a crate::content::ItemService,
        viewer: &'a UserContext,
        conn: &mut sqlx::PgConnection,
        candidates: &[Option<Item>],
        group_aware: bool,
    ) -> ViewAccess<'a> {
        let groups = if group_aware {
            Some(items.group_prefetch(conn, candidates, "view", viewer).await)
        } else {
            None
        };
        let through = items.comments_viewed_through(candidates, viewer).await;
        Self {
            items,
            viewer,
            groups,
            through,
        }
    }

    /// Whether the viewer may see `item`.
    pub(crate) async fn allows(&self, item: Option<&Item>) -> bool {
        match (item, &self.groups) {
            (Some(item), Some(groups)) => self
                .items
                .check_access_prefetched(item, "view", self.viewer, groups, Some(&self.through))
                .await
                .unwrap_or(false),
            (Some(item), None) => self
                .items
                .check_access_through(item, "view", self.viewer, &self.through)
                .await
                .unwrap_or(false),
            (None, _) => false,
        }
    }
}

/// The item a returned gather row is of: what the field decisions, the row's
/// address, its byline and its files are decided by, whatever the row itself
/// calls `id`, `type` or `author_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowItem {
    /// The item's id.
    pub(crate) id: Uuid,
    /// The item's type.
    pub(crate) item_type: String,
    /// The item's author.
    pub(crate) author_id: Uuid,
    /// The code of the item's kind.
    pub(crate) kind: i16,
    /// Whether it is a translation of a profile, known once the fields of the row are
    /// decided: its values are then the profile's in every rule.
    pub(crate) of_profile: bool,
}

impl RowItem {
    /// Whether what it holds is a profile's.
    pub(crate) fn holds_a_profile(&self) -> bool {
        self.of_profile || self.kind == crate::content::kind::PROFILE_CODE
    }

    /// The type whose fields it holds.
    pub(crate) fn fields_of(&self) -> &str {
        match self.of_profile {
            true => crate::content::kind::PROFILE_TYPE,
            false => &self.item_type,
        }
    }
}

impl From<&Item> for RowItem {
    fn from(item: &Item) -> Self {
        Self {
            id: item.id,
            item_type: item.item_type.clone(),
            author_id: item.author_id,
            kind: item.kind,
            of_profile: false,
        }
    }
}

/// Remove the kernel's columns from an item gather row, and the copy column
/// (`item.filter_values`, B207) a row selected as `item.*` carries: it repeats
/// some of `fields` for the indexes, and is not part of an item.
pub(crate) fn strip_reserved_columns(row: &mut serde_json::Value) {
    if let Some(obj) = row.as_object_mut() {
        obj.remove(crate::gather::field_sql::COPY_COLUMN);
        obj.retain(|key, _| !key.starts_with(RESERVED_PREFIX));
    }
}

/// Item gather rows on their way out, without the kernel's columns, and beside
/// each the item it is of.
#[derive(Debug, Default)]
pub(crate) struct ItemRows {
    /// The rows, as the gather projected them.
    pub(crate) rows: Vec<serde_json::Value>,
    /// The item of each of `rows`, in order. Empty for rows that are not
    /// items (a plugin's own table, a record type).
    pub(crate) items: Vec<RowItem>,
}

impl ItemRows {
    /// The rows SQL returned: the item of each is read from its reserved
    /// columns and those are removed. A row that does not say which item it
    /// is is dropped, never guessed at.
    pub(crate) fn from_projected(projected: Vec<serde_json::Value>) -> Self {
        let mut page = Self::default();
        for mut row in projected {
            if let Some(item) = access_item_from_row(&row) {
                strip_reserved_columns(&mut row);
                page.push(row, RowItem::from(&item));
            }
        }
        page
    }

    /// Rows that are not items.
    pub(crate) fn not_items(rows: Vec<serde_json::Value>) -> Self {
        Self {
            rows,
            items: Vec::new(),
        }
    }

    /// Add `row`, of `item`.
    /// The words of a translation that are part of a field are put in place.
    pub(crate) fn push(&mut self, mut row: serde_json::Value, item: RowItem) {
        if let Some(fields) = row.get_mut("fields") {
            crate::content::translation::put_words(fields);
        }
        self.rows.push(row);
        self.items.push(item);
    }
}

/// The id of the item a projected row is of, before its reserved columns are
/// removed.
pub(crate) fn row_item_id(row: &serde_json::Value) -> Option<Uuid> {
    parse_uuid(row.as_object()?, ACCESS_ID_COLUMN)
}

/// Reconstruct the access-relevant slice of an [`Item`] from a projected gather
/// row (`row_to_json` output). Only the fields [`crate::content::ItemService::check_access`]
/// reads are populated (id, type, author_id, status, stage_id, kind, and the
/// declared access fields from [`ACCESS_FIELDS_COLUMN`] when the row carries
/// them); the rest carry harmless defaults. Reads the reserved
/// [`ACCESS_COLUMNS`] and nothing else of the row. Returns `None` if one is
/// missing or does not parse: such a row cannot be access-checked, and the
/// caller must drop it (deny); none of the six is ever defaulted. A row without
/// [`ACCESS_FIELDS_COLUMN`] has `fields` null, as when no plugin declares any.
pub(crate) fn access_item_from_row(row: &serde_json::Value) -> Option<Item> {
    let obj = row.as_object()?;
    let small_int = |key: &str| {
        obj.get(key)
            .and_then(serde_json::Value::as_i64)
            .and_then(|n| i16::try_from(n).ok())
    };
    let id = parse_uuid(obj, ACCESS_ID_COLUMN)?;
    let item_type = obj.get(ACCESS_TYPE_COLUMN)?.as_str()?.to_string();
    let status = small_int(ACCESS_STATUS_COLUMN)?;
    let author_id = parse_uuid(obj, ACCESS_AUTHOR_COLUMN)?;
    let stage_id = parse_uuid(obj, ACCESS_STAGE_COLUMN)?;
    let kind = small_int(ACCESS_KIND_COLUMN)?;

    Some(Item {
        id,
        current_revision_id: None,
        item_type,
        title: String::new(),
        author_id,
        status,
        created: 0,
        changed: 0,
        promote: 0,
        sticky: 0,
        // The plugins' declared fields alone, as the row shows them; the
        // check sends each plugin its own of these.
        fields: obj
            .get(ACCESS_FIELDS_COLUMN)
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        stage_id,
        language: "en".to_string(),
        item_group_id: Uuid::nil(),
        retention_days: None,
        comment_mode: None,
        kind,
    })
}

/// The item field that decides who may see `path`, a path below `fields`: its
/// top level one, or for a word of a translation (`_words.booking.title`) the
/// field the word is a part of.
pub(crate) fn governing_field(path: &str) -> &str {
    let mut names = path.split('.');
    match (names.next(), names.next()) {
        (Some(WORDS), Some(field)) => field,
        (Some(field), _) => field,
        (None, _) => path,
    }
}

/// What a filter, a sort or a selected column of a gather reads of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reads<'a> {
    /// A column everybody who may open the item is shown.
    Plain,
    /// The field of this name.
    Field(&'a str),
    /// Every field at once: the column of them, or one made of them.
    Whole,
    /// A name that is not known, which may be anything.
    Anything,
}

impl<'a> Reads<'a> {
    /// What the name `field` reads.
    pub(crate) fn of(field: &'a str) -> Self {
        match field.strip_prefix("fields.") {
            _ if names_all_words(field) => Self::Whole,
            Some(path) => Self::Field(governing_field(path)),
            None if super::query_builder::PLAIN_ITEM_COLUMNS.contains(&field) => Self::Plain,
            None if matches!(
                field,
                "fields" | "search_vector" | super::field_sql::COPY_COLUMN
            ) =>
            {
                Self::Whole
            }
            None => Self::Anything,
        }
    }

    /// What `filter` reads. A tag or a plugin's operator reads the field of the
    /// name it gives, with `fields.` before it or not. A search or a ranked
    /// filter reads none by its name. A search answers from the words made of the
    /// fields, and those of a comment are what everybody is shown, asked again without
    /// what a plugin hides from the viewer (`crate::search::entries`).
    pub(crate) fn of_filter(filter: &'a super::types::QueryFilter) -> Self {
        use super::types::FilterOperator::{
            Custom, Exists, HasAllTags, HasAnyTag, HasTag, HasTagOrDescendants, NotExists,
        };
        match &filter.operator {
            HasTag | HasAnyTag | HasAllTags | HasTagOrDescendants | Custom(_) => {
                let path = filter.field.strip_prefix("fields.");
                Self::Field(governing_field(path.unwrap_or(&filter.field)))
            }
            Exists | NotExists => Self::Plain,
            operator if !operator.is_column_comparison() => Self::Plain,
            _ => Self::of(&filter.field),
        }
    }

    /// Whether it reads one of `fields`.
    pub(crate) fn any_of(self, fields: &[String]) -> bool {
        match self {
            Self::Plain => false,
            Self::Field(name) => fields.iter().any(|f| f == name),
            Self::Whole | Self::Anything => !fields.is_empty(),
        }
    }
}

/// Whether `name`, a field a gather names, is the words of every field of a
/// translation at once. No one decision is about them, so none is asked for:
/// a definition that names them is refused.
pub(crate) fn names_all_words(name: &str) -> bool {
    name.strip_prefix("fields.") == Some(WORDS)
}

/// For a gather that projects an **explicit** field list, map each output key
/// that comes from a dynamic item field (`fields.<name>` projections) to the
/// item field name the field-access decision is keyed on. Raw column
/// projections (e.g. `title`, `status`) are not dynamic fields and are omitted
/// (they are never governed by `tap_field_access`).
///
/// The output key is the projection's label when set, else the JSONB path — the
/// same aliasing the query builder's `add_select_fields` applies. A nested path
/// (`fields.meta.sub`) is governed by its **top-level** field (`meta`), since
/// field access is per top-level field ([`governing_field`]).
pub(crate) fn field_projection_map(fields: &[QueryField]) -> Vec<(String, String)> {
    let mut map = Vec::new();
    for field in fields {
        if let Some(path) = field.field_name.strip_prefix("fields.") {
            let output_key = field.result_key().to_string();
            map.push((output_key, governing_field(path).to_string()));
        }
    }
    map
}

/// For a gather that projects an **explicit** field list, the output keys of the
/// projections of the whole `fields` column (the field named exactly `fields`,
/// with or without a label).
///
/// Such a projection carries the same nested object `SELECT item.*` does, so it
/// is filtered the same way: per key of the nested object, not per projection.
/// [`field_projection_map`] cannot express that (it maps one output key to one
/// item field), which is why a whole `fields` projection used to map to nothing
/// and come back unfiltered. The key is the projection's
/// [`QueryField::result_key`], the same rule the query builder aliases by.
pub(crate) fn whole_fields_projection_keys(fields: &[QueryField]) -> Vec<String> {
    fields
        .iter()
        .filter(|field| field.field_name == "fields")
        .map(|field| field.result_key().to_string())
        .collect()
}

/// Remove every key `decisions` denies from a nested `fields` object, and its
/// words from the words of a translation; a field with no decision is kept
/// (fail-open).
fn retain_allowed_fields(
    fields: &mut serde_json::Map<String, serde_json::Value>,
    decisions: &HashMap<String, bool>,
) {
    let allowed = |field: &String| decisions.get(field).copied().unwrap_or(true);
    fields.retain(|k, _| allowed(k));
    if let Some(words) = fields.get_mut(WORDS).and_then(|v| v.as_object_mut()) {
        words.retain(|k, _| allowed(k));
    }
}

/// The item fields a whole `fields` object holds something of: its keys, and
/// the fields the words of a translation in it are parts of.
fn fields_within(fields: Option<&serde_json::Value>) -> impl Iterator<Item = &String> {
    let fields = fields.and_then(|v| v.as_object());
    let words = fields
        .and_then(|f| f.get(WORDS))
        .and_then(|v| v.as_object());
    fields
        .into_iter()
        .chain(words)
        .flat_map(|object| object.keys())
        .filter(|key| *key != WORDS)
}

/// The item field names `apply_field_filtering` asks the field access
/// decision about for one row, each once, in the order first met: for a
/// `SELECT item.*` row, the keys of its nested `fields` object; otherwise the
/// item field behind each explicit `fields.*` projection, then the keys of
/// each whole `fields` projection's object. Pure, so the Lean differential
/// test (B400b) can ask what the service asks.
pub(crate) fn field_names_to_decide(
    row: &serde_json::Value,
    is_star: bool,
    field_map: &[(String, String)],
    whole_fields_keys: &[String],
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut note = |name: &str| {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    };
    if is_star {
        fields_within(row.get("fields")).for_each(|name| note(name));
    } else {
        for (_out, item_field) in field_map {
            note(item_field);
        }
        // A whole `fields` projection is decided per nested key, as the
        // star case is.
        for key in whole_fields_keys {
            fields_within(row.get(key)).for_each(|name| note(name));
        }
    }
    names
}

/// Drop the fields the viewer may not see from one projected gather row
/// (Story 3.4 tier-2), given the per-type field-access `decisions` (a `false`
/// value = deny). Pure so the drop mechanics are unit-tested without a DB or a
/// denying plugin (the decision itself is validated end-to-end in Story 3.8).
///
/// - `SELECT item.*` rows (`is_star`): denied keys are removed from the row's
///   nested `fields` object; every other key is untouched.
/// - Explicit-field rows: the row is rebuilt to only its originally-requested
///   `output_keys`, minus any whose backing dynamic field was denied — which
///   also strips any column the gather did not ask for. A projection of the whole `fields` column (its output key in
///   `whole_fields_keys`, see [`whole_fields_projection_keys`]) is filtered
///   exactly like the star case: denied keys are removed from its object.
pub(crate) fn filter_row_fields(
    row: &mut serde_json::Value,
    is_star: bool,
    field_map: &[(String, String)],
    whole_fields_keys: &[String],
    output_keys: &[String],
    decisions: Option<&HashMap<String, bool>>,
) {
    if is_star {
        if let Some(fields) = row.get_mut("fields").and_then(|v| v.as_object_mut())
            && let Some(decisions) = decisions
        {
            retain_allowed_fields(fields, decisions);
        }
    } else if let Some(obj) = row.as_object_mut() {
        if let Some(decisions) = decisions {
            for key in whole_fields_keys {
                if let Some(fields) = obj.get_mut(key).and_then(|v| v.as_object_mut()) {
                    retain_allowed_fields(fields, decisions);
                }
            }
        }
        let denied: HashSet<&str> = field_map
            .iter()
            .filter(|(_out, item_field)| {
                decisions
                    .and_then(|d| d.get(item_field))
                    .copied()
                    .map(|allowed| !allowed)
                    .unwrap_or(false)
            })
            .map(|(out, _)| out.as_str())
            .collect();
        obj.retain(|k, _| output_keys.iter().any(|o| o == k) && !denied.contains(k.as_str()));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {

    /// The path of a read of `stages` as `viewer`, where `known` exist.
    fn path(viewer: &UserContext, stages: &[Uuid], known: &[Stage]) -> PagePath {
        PagePath::choose(
            false,
            false,
            true,
            ListedKinds::default(),
            viewer,
            stages,
            known,
        )
    }

    fn stage(visibility: StageVisibility) -> Stage {
        Stage {
            id: Uuid::now_v7(),
            label: String::new(),
            description: None,
            machine_name: String::new(),
            visibility,
            is_default: false,
            copied: false,
            weight: 0,
            created: 0,
            changed: 0,
        }
    }

    fn reader() -> UserContext {
        UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()])
    }

    /// The path on a site whose plugins vote.
    fn voted(
        viewer: &UserContext,
        published_only: bool,
        stages: &[Uuid],
        known: &[Stage],
    ) -> PagePath {
        PagePath::choose(
            true,
            published_only,
            true,
            ListedKinds::default(),
            viewer,
            stages,
            known,
        )
    }

    /// The anonymous visitor who holds `access content`.
    fn visitor() -> UserContext {
        let mut visitor = UserContext::anonymous();
        visitor.permissions = vec!["access content".to_string()];
        visitor
    }

    /// Signed in, an administrator, or anonymous without `access content`.
    #[test]
    fn a_plugin_that_votes_sends_every_other_viewer_to_the_scan() {
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        for viewer in [UserContext::anonymous(), reader(), admin] {
            for published_only in [false, true] {
                assert_eq!(
                    voted(&viewer, published_only, &[LIVE_STAGE_ID], &[]),
                    PagePath::Scan
                );
            }
        }
    }

    #[test]
    fn a_vote_does_not_send_a_visitors_published_listing_to_the_scan() {
        let PagePath::Sql(Some(rule)) = voted(&visitor(), true, &[LIVE_STAGE_ID], &[]) else {
            panic!("a site rule");
        };
        assert!(rule.is_published_only());
        assert_eq!(
            voted(&visitor(), false, &[LIVE_STAGE_ID], &[]),
            PagePath::Scan,
            "a draft may be a candidate, and a vote decides it"
        );
    }

    /// Past the votes, the visitor meets the checks every viewer meets.
    #[test]
    fn a_visitor_past_the_votes_still_meets_the_other_checks() {
        let internal = stage(StageVisibility::Internal);
        let accessible = stage(StageVisibility::Accessible);
        let (hidden, open) = ([internal.id], [accessible.id, LIVE_STAGE_ID]);
        let known = [internal, accessible];
        assert_eq!(voted(&visitor(), true, &hidden, &known), PagePath::Scan);
        assert_eq!(voted(&visitor(), true, &open, &[]), PagePath::Scan);
        assert!(matches!(
            voted(&visitor(), true, &open, &known),
            PagePath::Sql(Some(_))
        ));
        for (stage_aware, media) in [(false, false), (true, true)] {
            assert_eq!(
                PagePath::choose(
                    true,
                    true,
                    stage_aware,
                    ListedKinds {
                        media,
                        ..Default::default()
                    },
                    &visitor(),
                    &[LIVE_STAGE_ID],
                    &[]
                ),
                PagePath::Scan
            );
        }
    }

    #[test]
    fn a_read_of_live_is_decided_by_sql() {
        let PagePath::Sql(Some(rule)) = path(&reader(), &[LIVE_STAGE_ID], &[]) else {
            panic!("a site rule");
        };
        assert!(rule.is_published_only());
    }

    #[test]
    fn an_administrator_needs_no_rule() {
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        let unknown = [Uuid::now_v7(), LIVE_STAGE_ID];
        assert_eq!(path(&admin, &unknown, &[]), PagePath::Sql(None));
    }

    #[test]
    fn the_viewers_own_items_are_named_by_their_id() {
        let mut author = reader();
        author.permissions = vec!["view own content".to_string()];
        let PagePath::Sql(Some(rule)) = path(&author, &[LIVE_STAGE_ID], &[]) else {
            panic!("a site rule");
        };
        assert!(rule.as_sql().contains(&author.id.to_string()), "{rule:?}");
    }

    #[test]
    fn an_internal_stage_is_scanned_for_the_anonymous_only() {
        let internal = stage(StageVisibility::Internal);
        let stages = [internal.id, LIVE_STAGE_ID];
        let known = [internal];
        assert_eq!(
            path(&UserContext::anonymous(), &stages, &known),
            PagePath::Scan
        );
        let PagePath::Sql(Some(rule)) = path(&reader(), &stages, &known) else {
            panic!("a site rule");
        };
        assert!(rule.as_sql().contains("item.stage_id NOT IN"), "{rule:?}");
    }

    #[test]
    fn a_stage_the_rule_cannot_name_is_scanned() {
        let missing = [Uuid::now_v7(), LIVE_STAGE_ID];
        assert_eq!(path(&reader(), &missing, &[]), PagePath::Scan);
        assert_eq!(
            PagePath::choose(
                false,
                false,
                false,
                ListedKinds::default(),
                &reader(),
                &[LIVE_STAGE_ID],
                &[]
            ),
            PagePath::Scan,
            "a read of every stage names none"
        );
    }

    /// A gather that lists menu links is exact in SQL only for the people who may
    /// change the site's menus: a link to a path, or to an item a group opens, is
    /// the item check's to decide.
    #[test]
    fn a_link_listing_is_scanned_unless_the_viewer_edits_menus() {
        let links = |viewer: &UserContext| {
            let lists = ListedKinds {
                links: true,
                ..Default::default()
            };
            PagePath::choose(false, false, true, lists, viewer, &[LIVE_STAGE_ID], &[])
        };
        assert_eq!(links(&reader()), PagePath::Scan);
        assert_eq!(links(&UserContext::anonymous()), PagePath::Scan);
        let editor = UserContext::authenticated(
            Uuid::now_v7(),
            vec![crate::services::site_menu::permission_here().to_string()],
        );
        let PagePath::Sql(Some(rule)) = links(&editor) else {
            panic!("a menu editor's links are read by SQL");
        };
        assert_eq!(rule.link_sql(), Some(("item.kind = 7", false)));
        assert!(!rule.as_sql().contains("item.kind = 7"), "{rule:?}");
    }

    /// A tag's and a plugin's operator read the field of the name they are given,
    /// a plain column's name included; a comparison reads the column.
    #[test]
    fn a_filter_reads_the_field_its_operator_reads() {
        let reads = |field: &str, operator: serde_json::Value| -> Vec<bool> {
            let filter: crate::gather::types::QueryFilter = serde_json::from_value(
                serde_json::json!({ "field": field, "operator": operator, "value": "x" }),
            )
            .unwrap();
            ["mood", "title"]
                .map(|hidden| Reads::of_filter(&filter).any_of(&[hidden.to_string()]))
                .to_vec()
        };
        let custom = || serde_json::json!({ "custom": "jsonb_array_contains" });
        for operator in [serde_json::json!("has_tag"), custom()] {
            assert_eq!(reads("mood", operator.clone()), [true, false]);
            assert_eq!(reads("fields.mood", operator.clone()), [true, false]);
            assert_eq!(reads("title", operator), [false, true]);
        }
        let equals = || serde_json::json!("equals");
        assert_eq!(reads("title", equals()), [false, false]);
        assert_eq!(reads("fields.mood.deeper", equals()), [true, false]);
        assert_eq!(reads("fields._words.mood.x", equals()), [true, false]);
        for whole in ["fields", "fields._words", "no_such_column"] {
            assert_eq!(reads(whole, equals()), [true, true], "{whole}");
        }
        assert!(!Reads::Anything.any_of(&[]));
    }

    /// The profile rule is all in SQL, so a listing of profiles needs no scan.
    #[test]
    fn a_profile_listing_is_decided_by_sql() {
        let lists = ListedKinds {
            profiles: true,
            ..ListedKinds::default()
        };
        let people = UserContext::authenticated(
            Uuid::now_v7(),
            vec![crate::access::profile::ACCESS_USER_PROFILES.to_string()],
        );
        for viewer in [visitor(), reader(), people] {
            assert!(lists.exact_for(&viewer));
        }
    }

    /// The SQL rule admits no translation, so whoever reads a listing of them,
    /// but the administrator, reads it through the item check.
    #[test]
    fn a_translation_listing_is_scanned_for_everyone_but_the_administrator() {
        let translations = |viewer: &UserContext| {
            let lists = ListedKinds {
                translations: true,
                ..Default::default()
            };
            PagePath::choose(false, false, true, lists, viewer, &[LIVE_STAGE_ID], &[])
        };
        let translator = UserContext::authenticated(
            Uuid::now_v7(),
            vec![crate::access::translation::TRANSLATE_CONTENT.to_string()],
        );
        assert_eq!(translations(&translator), PagePath::Scan);
        assert_eq!(translations(&UserContext::anonymous()), PagePath::Scan);
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        assert_eq!(translations(&admin), PagePath::Sql(None));
    }

    /// Only a gather of comments alone is one: beside content, comments leave
    /// the count to the SQL of content, which admits none.
    #[test]
    fn a_listing_of_content_and_comments_is_no_comment_listing() {
        let lists = |kinds: serde_json::Value| {
            let definition: crate::gather::types::QueryDefinition =
                serde_json::from_value(serde_json::json!({ "base_table": "item", "kinds": kinds }))
                    .unwrap();
            ListedKinds::of(&definition).comments
        };
        assert!(lists(serde_json::json!(["comment"])));
        assert!(!lists(serde_json::json!(["content", "comment"])));
        assert!(!lists(serde_json::json!([])));
    }

    /// A gather that lists comments is read by the scan: whether a comment may
    /// be seen is decided by the item it is on.
    #[test]
    fn a_comment_listing_is_scanned_for_all_but_an_administrator() {
        let comments = |viewer: &UserContext| {
            let lists = ListedKinds {
                comments: true,
                ..ListedKinds::default()
            };
            PagePath::choose(false, false, true, lists, viewer, &[LIVE_STAGE_ID], &[])
        };
        let moderator =
            UserContext::authenticated(Uuid::now_v7(), vec!["administer comments".to_string()]);
        for viewer in [reader(), UserContext::anonymous(), moderator] {
            assert_eq!(comments(&viewer), PagePath::Scan);
        }
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        assert_eq!(comments(&admin), PagePath::Sql(None));
    }

    /// A gather that lists media is exact in SQL only for a viewer who sees
    /// every media item; anyone else's media rows are decided by the item
    /// check, which counts a using item a group or another stage opens.
    #[test]
    fn a_media_listing_is_scanned_unless_the_viewer_sees_all_media() {
        let media = |viewer: &UserContext| {
            let lists = ListedKinds {
                media: true,
                ..Default::default()
            };
            PagePath::choose(false, false, true, lists, viewer, &[LIVE_STAGE_ID], &[])
        };
        assert_eq!(media(&reader()), PagePath::Scan);
        assert_eq!(media(&UserContext::anonymous()), PagePath::Scan);
        for p in [
            "access media overview",
            "edit any media",
            "administer media",
        ] {
            let holder = UserContext::authenticated(Uuid::now_v7(), vec![p.to_string()]);
            let PagePath::Sql(Some(rule)) = media(&holder) else {
                panic!("{p}: a site rule");
            };
            assert_eq!(rule.media_sql(), Some("item.kind = 5"), "{p}");
        }
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        assert_eq!(media(&admin), PagePath::Sql(None));
        // A listing of content alone is decided by SQL as before.
        assert!(matches!(
            path(&reader(), &[LIVE_STAGE_ID], &[]),
            PagePath::Sql(Some(_))
        ));
    }

    fn protected(permission: &str) -> GatherQuery {
        serde_json::from_value(serde_json::json!({
            "query_id": "q",
            "label": "Q",
            "description": null,
            "definition": {"access": {"permission": permission}},
            "display": {},
            "plugin": "core"
        }))
        .unwrap()
    }

    #[test]
    fn a_gather_without_a_permission_is_open_to_anyone() {
        let open = GatherQuery::default();
        assert_eq!(authorize_gather(&UserContext::anonymous(), &open), Ok(()));
    }

    #[test]
    fn an_anonymous_visitor_without_the_permission_is_told_to_log_in() {
        assert_eq!(
            authorize_gather(&UserContext::anonymous(), &protected("view devices")),
            Err(GatherDenied::Anonymous {
                permission: "view devices".to_string()
            })
        );
    }

    #[test]
    fn a_signed_in_user_without_the_permission_is_forbidden() {
        let user = UserContext::authenticated(Uuid::new_v4(), vec!["access content".to_string()]);
        assert_eq!(
            authorize_gather(&user, &protected("view devices")),
            Err(GatherDenied::Forbidden {
                permission: "view devices".to_string()
            })
        );
    }

    #[test]
    fn the_holder_and_an_admin_may_run_it() {
        let holder = UserContext::authenticated(Uuid::new_v4(), vec!["view devices".to_string()]);
        assert_eq!(
            authorize_gather(&holder, &protected("view devices")),
            Ok(())
        );
        let admin = UserContext::administrator(Uuid::new_v4(), vec![]);
        assert_eq!(authorize_gather(&admin, &protected("view devices")), Ok(()));
    }

    #[test]
    fn an_anonymous_role_holding_the_permission_lets_anonymous_in() {
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["view devices".to_string()];
        assert_eq!(
            authorize_gather(&anonymous, &protected("view devices")),
            Ok(())
        );
    }

    use super::*;
    use crate::gather::types::QueryField;

    /// Resolve the access tuning from an explicit settings map. Nothing global
    /// is involved, which is what the `LazyLock` statics made impossible.
    fn access_from_map(pairs: &[(&str, &str)]) -> GatherAccessConfig {
        let settings: HashMap<&str, &str> = pairs.iter().copied().collect();
        GatherAccessConfig::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
    }

    #[test]
    fn access_config_defaults_when_nothing_is_configured() {
        assert_eq!(access_from_map(&[]), GatherAccessConfig::default());
        let defaults = GatherAccessConfig::default();
        assert_eq!(defaults.fetch_factor, 2);
        assert_eq!(defaults.max_scan, 1000);
        assert_eq!(defaults.max_backfill_rounds, 6);
        assert_eq!(defaults.semantic_search_max, 500);
    }

    #[test]
    fn access_config_reads_every_documented_setting() {
        let config = access_from_map(&[
            ("GATHER_ACCESS_FETCH_FACTOR", "3"),
            ("GATHER_ACCESS_MAX_SCAN", "250"),
            ("GATHER_ACCESS_MAX_ROUNDS", "4"),
            ("GATHER_SEMANTIC_SEARCH_MAX", "120"),
        ]);
        assert_eq!(config.fetch_factor, 3);
        assert_eq!(config.max_scan, 250);
        assert_eq!(config.max_backfill_rounds, 4);
        assert_eq!(config.semantic_search_max, 120);
    }

    /// Zero, negative and unparseable all fall back. Zero matters most: a zero
    /// fetch factor makes the over-fetch window zero rows wide, so the backfill
    /// loop could never return a page.
    #[test]
    fn access_config_rejects_non_positive_values() {
        for bad in ["0", "-1", "", "lots", "2.5"] {
            let config = access_from_map(&[
                ("GATHER_ACCESS_FETCH_FACTOR", bad),
                ("GATHER_ACCESS_MAX_SCAN", bad),
                ("GATHER_ACCESS_MAX_ROUNDS", bad),
                ("GATHER_SEMANTIC_SEARCH_MAX", bad),
            ]);
            assert_eq!(
                config,
                GatherAccessConfig::default(),
                "{bad:?} must fall back to the documented defaults"
            );
        }
    }

    /// The columns the kernel projects, of one item.
    fn reserved_row() -> serde_json::Value {
        serde_json::json!({
            "_access_id": Uuid::now_v7(),
            "_access_type": "conference",
            "_access_status": 1,
            "_access_author_id": Uuid::now_v7(),
            "_access_stage_id": Uuid::now_v7(),
            "_access_kind": 3,
        })
    }

    #[test]
    fn access_item_reconstructs_from_the_reserved_columns() {
        let mut row = reserved_row();
        row["title"] = "X".into();
        row["fields"] = serde_json::json!({ "field_city": { "value": "Barga" } });
        let item = access_item_from_row(&row).unwrap();
        assert_eq!(row["_access_id"], item.id.to_string());
        assert_eq!(item.item_type, "conference");
        assert_eq!(row["_access_author_id"], item.author_id.to_string());
        assert_eq!(item.status, 1);
        assert_eq!(row["_access_stage_id"], item.stage_id.to_string());
        assert!(item.is_published());
        assert_eq!(item.kind, 3);
        assert!(access_item_from_row(&serde_json::json!("not an object")).is_none());
    }

    /// A row that lacks one of the reserved columns, or holds it in a form
    /// that does not read, is no item: never a nil author, the Live stage,
    /// status 0 or content. The row's own column of that name does not stand
    /// in for it.
    #[test]
    fn access_item_none_when_a_reserved_column_is_missing_or_unreadable() {
        for (reserved, column) in ACCESS_COLUMNS {
            let whole = reserved_row();
            let mut missing = whole.clone();
            missing.as_object_mut().unwrap().remove(reserved);
            assert!(access_item_from_row(&missing).is_none(), "no {reserved}");
            missing[column] = whole[reserved].clone();
            assert!(access_item_from_row(&missing).is_none(), "only {column}");
            for bad in [
                serde_json::Value::Null,
                serde_json::json!(70_000),
                serde_json::json!(1.5),
                serde_json::json!(["x"]),
            ] {
                let mut unreadable = whole.clone();
                unreadable[reserved] = bad.clone();
                assert!(
                    access_item_from_row(&unreadable).is_none(),
                    "{reserved} {bad}"
                );
            }
        }
        for reserved in [
            ACCESS_ID_COLUMN,
            ACCESS_AUTHOR_COLUMN,
            ACCESS_STAGE_COLUMN,
            ACCESS_STATUS_COLUMN,
            ACCESS_KIND_COLUMN,
        ] {
            let mut unreadable = reserved_row();
            unreadable[reserved] = "3".into();
            assert!(access_item_from_row(&unreadable).is_none(), "{reserved}");
        }
    }

    /// Rows leave with the item of each beside them and no kernel column; a
    /// row that is no item does not leave.
    #[test]
    fn rows_leave_with_their_items_and_without_the_kernels_columns() {
        let mut row = reserved_row();
        row[ACCESS_FIELDS_COLUMN] = serde_json::json!({"secret": 1});
        row[crate::gather::field_sql::COPY_COLUMN] = serde_json::json!({});
        row["id"] = "shown".into();
        let id = row["_access_id"].clone();
        let mut broken = row.clone();
        broken["_access_author_id"] = serde_json::Value::Null;
        let page = ItemRows::from_projected(vec![broken, row]);
        assert_eq!(page.rows, [serde_json::json!({"id": "shown"})]);
        assert_eq!(page.items.len(), 1);
        assert_eq!(id, page.items[0].id.to_string());
        assert_eq!(page.items[0].item_type, "conference");
    }

    fn field(name: &str, label: Option<&str>) -> QueryField {
        QueryField {
            field_name: name.to_string(),
            table_alias: None,
            label: label.map(str::to_string),
        }
    }

    /// The row `row_to_json` makes of a gather of `fields`, read from the
    /// SELECT list the builder writes: a column of the base table comes from
    /// `own`, one of a joined table from `joined`, and a `fields.` path is
    /// `stand_in`. A key selected twice keeps its last value, as parsing the
    /// row does.
    fn projected_row(
        fields: serde_json::Value,
        own: &serde_json::Value,
        joined: &serde_json::Value,
        stand_in: &serde_json::Value,
    ) -> serde_json::Value {
        let definition = serde_json::from_value(serde_json::json!({
            "base_table": "item", "fields": fields,
        }))
        .unwrap();
        let sql = crate::gather::GatherQueryBuilder::new(definition, LIVE_STAGE_ID).build(1, 1);
        let list = sql
            .strip_prefix("SELECT ")
            .and_then(|s| s.split_once(" FROM \"item\""))
            .unwrap()
            .0;
        // Split on the commas outside parentheses.
        let (mut columns, mut depth) = (vec![String::new()], 0);
        for c in list.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    columns.push(String::new());
                    continue;
                }
                _ => {}
            }
            columns.last_mut().unwrap().push(c);
        }
        let mut row = serde_json::Map::new();
        for column in columns {
            let column = column.trim();
            let (expr, alias) = match column.rsplit_once(" AS ") {
                Some((expr, alias)) => (expr, Some(alias.trim_matches('"'))),
                None => (column, None),
            };
            let (key, value) = if expr.starts_with('"') {
                let (table, name) = expr.split_once('.').unwrap();
                let name = name.trim_matches('"');
                let table = if table == "\"item\"" { own } else { joined };
                (alias.unwrap_or(name), &table[name])
            } else {
                (alias.unwrap(), stand_in)
            };
            row.insert(key.to_string(), value.clone());
        }
        serde_json::Value::Object(row)
    }

    /// Whatever takes the name of a column the access check reads, the item
    /// rebuilt from the row is the item: by a label, by a `fields.` path, by a
    /// joined table's column, and by the label of a plain column.
    #[test]
    fn the_rebuilt_item_is_the_items_own_whatever_a_field_is_called() {
        let columns = |status: i16| {
            serde_json::json!({
                "id": Uuid::now_v7(), "type": format!("type{status}"), "status": status,
                "author_id": Uuid::now_v7(), "stage_id": Uuid::now_v7(), "kind": status,
                "title": "a title",
            })
        };
        let (own, joined) = (columns(1), columns(0));
        let mut wrong = Vec::new();
        for column in ["id", "type", "status", "author_id", "stage_id"] {
            for (how, field) in [
                (
                    "label",
                    serde_json::json!({"field_name": "fields.x", "label": column}),
                ),
                (
                    "path",
                    serde_json::json!({"field_name": format!("fields.{column}")}),
                ),
                (
                    "joined column",
                    serde_json::json!({"field_name": column, "table_alias": "o"}),
                ),
                (
                    "plain column's label",
                    serde_json::json!({"field_name": "title", "label": column}),
                ),
            ] {
                let row = projected_row(
                    serde_json::json!([field]),
                    &own,
                    &joined,
                    &joined[column].as_str().map_or_else(
                        || serde_json::json!(joined[column].to_string()),
                        |s| serde_json::json!(s),
                    ),
                );
                let rebuilt = access_item_from_row(&row).map(|item| {
                    serde_json::json!({
                        "id": item.id, "type": item.item_type, "status": item.status,
                        "author_id": item.author_id, "stage_id": item.stage_id,
                        "kind": item.kind, "title": "a title",
                    })
                });
                match rebuilt {
                    Some(rebuilt) if rebuilt == own => {}
                    Some(rebuilt) => wrong.push(format!(
                        "{column} by {how}: {} for {}",
                        rebuilt[column], own[column]
                    )),
                    None => wrong.push(format!("{column} by {how}: no item")),
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of 20 rebuilt wrong:\n  {}",
            wrong.len(),
            wrong.join("\n  ")
        );
    }

    #[test]
    fn filter_row_star_drops_denied_fields_only() {
        let mut row = serde_json::json!({
            "id": "x", "type": "person",
            "fields": { "name": "Ada", "ssn": "123", "salary": "9" },
        });
        let mut decisions = HashMap::new();
        decisions.insert("ssn".to_string(), false); // deny
        decisions.insert("salary".to_string(), true); // allow
        // "name" absent from decisions ⇒ kept: it was not asked about.
        filter_row_fields(&mut row, true, &[], &[], &[], Some(&decisions));
        let fields = row.get("fields").unwrap().as_object().unwrap();
        assert!(!fields.contains_key("ssn"), "denied field must be dropped");
        assert!(fields.contains_key("salary"));
        assert!(
            fields.contains_key("name"),
            "a field not asked about is kept"
        );
        // Non-field keys untouched.
        assert_eq!(row.get("type").unwrap(), "person");
    }

    #[test]
    fn filter_row_explicit_drops_denied_and_strips_unrequested_columns() {
        // Requested "title" + "ssn" (from fields.ssn), and a row that also
        // carries columns nobody asked for.
        let mut row = serde_json::json!({
            "title": "T",
            "ssn": "123",
            "id": "abc", "type": "person", "status": 1,
            "author_id": "a", "stage_id": "s", "_access_kind": 0,
        });
        let field_map = vec![("ssn".to_string(), "ssn".to_string())];
        let output_keys = vec!["title".to_string(), "ssn".to_string()];
        let mut decisions = HashMap::new();
        decisions.insert("ssn".to_string(), false); // deny ssn
        filter_row_fields(
            &mut row,
            false,
            &field_map,
            &[],
            &output_keys,
            Some(&decisions),
        );
        let obj = row.as_object().unwrap();
        assert!(obj.contains_key("title"), "requested non-field column kept");
        assert!(!obj.contains_key("ssn"), "denied projected field dropped");
        // Columns the gather did not ask for are stripped from the output.
        for col in [
            "id",
            "type",
            "status",
            "author_id",
            "stage_id",
            "_access_kind",
        ] {
            assert!(!obj.contains_key(col), "column {col} must be stripped");
        }
    }

    #[test]
    fn filter_row_explicit_keeps_allowed_field() {
        let mut row = serde_json::json!({
            "ssn": "123", "id": "abc", "type": "person",
        });
        let field_map = vec![("ssn".to_string(), "ssn".to_string())];
        let output_keys = vec!["ssn".to_string()];
        // No decision / allow ⇒ kept; access columns still stripped.
        filter_row_fields(&mut row, false, &field_map, &[], &output_keys, None);
        let obj = row.as_object().unwrap();
        assert!(obj.contains_key("ssn"));
        assert!(!obj.contains_key("id"));
        assert!(!obj.contains_key("type"));
    }

    /// A word of a translation is decided as the field it is a part of, in a
    /// column that names it and in the whole `fields` of a row.
    #[test]
    fn a_word_of_a_translation_is_decided_as_its_field() {
        for (path, governs) in [
            ("booking", "booking"),
            ("booking.title", "booking"),
            ("_words.booking.title", "booking"),
            ("_words.booking", "booking"),
        ] {
            assert_eq!(governing_field(path), governs, "{path}");
        }
        assert!(names_all_words("fields._words"));
        assert!(!names_all_words("fields._words.booking.title"));

        let row = serde_json::json!({ "fields": {
            "tagline": "Quieto", "_words": { "booking": { "title": "x" }, "map": { "title": "y" } }
        }});
        let asked = field_names_to_decide(&row, true, &[], &[]);
        assert_eq!(asked, ["tagline", "booking", "map"]);
        let mut fields = row["fields"].as_object().unwrap().clone();
        retain_allowed_fields(
            &mut fields,
            &HashMap::from([("booking".to_string(), false)]),
        );
        assert_eq!(
            serde_json::Value::Object(fields),
            serde_json::json!({ "tagline": "Quieto", "_words": { "map": { "title": "y" } } })
        );
    }

    #[test]
    fn field_projection_map_only_dynamic_fields() {
        let fields = vec![
            field("title", None),                // raw column — omitted
            field("fields.ssn", None),           // dynamic — key "ssn" -> "ssn"
            field("fields.salary", Some("pay")), // labeled — key "pay" -> "salary"
            field("fields.meta.sub", Some("m")), // nested — key "m" -> "meta"
        ];
        let map = field_projection_map(&fields);
        assert_eq!(
            map,
            vec![
                ("ssn".to_string(), "ssn".to_string()),
                ("pay".to_string(), "salary".to_string()),
                ("m".to_string(), "meta".to_string()),
            ]
        );
    }

    /// The whole `fields` column, unlabelled: its output key is `fields`, and
    /// `field_projection_map` still maps nothing for it.
    #[test]
    fn whole_fields_projection_unlabelled_is_recognised() {
        let fields = vec![field("title", None), field("fields", None)];
        assert_eq!(whole_fields_projection_keys(&fields), vec!["fields"]);
        assert!(field_projection_map(&fields).is_empty());
    }

    /// Labelled, a plain column keeps its own name as its key (it is projected
    /// unaliased), so the label does not hide it from the filter.
    #[test]
    fn whole_fields_projection_labelled_is_recognised() {
        let fields = vec![field("fields", Some("All"))];
        assert_eq!(whole_fields_projection_keys(&fields), vec!["fields"]);
        assert!(whole_fields_projection_keys(&[field("fields.ssn", None)]).is_empty());
    }

    fn whole_fields_row_filtered(label: Option<&str>) -> serde_json::Value {
        let projected = vec![field("title", None), field("fields", label)];
        let mut row = serde_json::json!({
            "title": "T",
            "fields": { "name": "Ada", "ssn": "123", "salary": "9" },
            "id": "abc", "type": "person", "status": 1,
            "author_id": "a", "stage_id": "s",
        });
        let output_keys: Vec<String> = projected
            .iter()
            .map(|f| f.result_key().to_string())
            .collect();
        let mut decisions = HashMap::new();
        decisions.insert("ssn".to_string(), false);
        decisions.insert("salary".to_string(), true);
        filter_row_fields(
            &mut row,
            false,
            &field_projection_map(&projected),
            &whole_fields_projection_keys(&projected),
            &output_keys,
            Some(&decisions),
        );
        row
    }

    #[test]
    fn filter_row_whole_fields_unlabelled_drops_denied_fields() {
        let row = whole_fields_row_filtered(None);
        let fields = row.get("fields").unwrap().as_object().unwrap();
        assert!(!fields.contains_key("ssn"), "denied field must be dropped");
        assert!(fields.contains_key("salary"));
        assert!(fields.contains_key("name"), "un-opinioned field kept");
        let obj = row.as_object().unwrap();
        assert!(obj.contains_key("title"));
        assert!(!obj.contains_key("id"), "access columns still stripped");
    }

    #[test]
    fn filter_row_whole_fields_labelled_drops_denied_fields() {
        let row = whole_fields_row_filtered(Some("All"));
        let fields = row.get("fields").unwrap().as_object().unwrap();
        assert!(!fields.contains_key("ssn"), "denied field must be dropped");
        assert!(fields.contains_key("salary"));
        assert!(fields.contains_key("name"));
    }
}
