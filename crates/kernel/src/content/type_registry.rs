//! Content type registry.
//!
//! Manages content type definitions collected from plugins via tap_item_info
//! and synced to the database. Holds them in a Moka cache whose entries never
//! expire on a clock (B332): every write updates the cache and bumps the
//! cross-server generation, and a background reload task rereads the rows so
//! that a change this server missed (a config import, a second server, a direct
//! database write) becomes visible within one reload interval.
//!
//! A type is known by its site and its name (hosted tenancy part S5): the
//! catalogue is held once and shared, and each site's own types beside it, so
//! every read answers the request's site its own type first
//! ([`crate::models::item_type`] has the rule), from memory. A site's change
//! drops that site's entries on every server and no other's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use moka::sync::Cache;
use sqlx::{AssertSqlSafe, PgPool};
use tracing::{info, warn};
use uuid::Uuid;

use crate::content::comment_fields;
use crate::content::comment_kind::COMMENT_TYPE;
use crate::content::comment_settings::{CommentMode, CommentSettings};
use crate::content::declared;
use crate::content::rules::{self, TypeRules};
use crate::content::translation::Parts;
use crate::content::unique_check;
use crate::metrics::{CacheName, Metrics};
use crate::models::item_type::{ITEM_TYPE_COLS, OpenedItemType};
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::models::{CreateItemType, ItemType};
use crate::tap::TapDispatcher;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition, FieldType};

/// The machine name of a site's own type, or of a shared one (`None`).
type Owner = Option<Uuid>;

/// The shortest reload interval the registry accepts. `tokio::time::interval`
/// panics on zero, which would end the reload task and leave a type deleted
/// behind this server's back cached until a restart.
const MIN_RELOAD_INTERVAL: Duration = Duration::from_secs(1);

/// Maximum entries in the content type cache.
///
/// Far above the dozens of types typical of a large site. Sites exceeding
/// this capacity can still evict entries by size.
const MAX_CAPACITY: u64 = 500;

/// Maximum entries in the cache of sites' own content types, across all sites.
const MAX_SITE_CAPACITY: u64 = 100_000;

/// Registry of content types.
///
/// Content types are collected from plugins at startup and cached
/// in memory for fast access. A background task periodically reloads
/// all types from the database to pick up external changes.
#[derive(Clone)]
pub struct ContentTypeRegistry {
    inner: Arc<ContentTypeRegistryInner>,
}

struct ContentTypeRegistryInner {
    pool: PgPool,

    /// Every row of `item_type`, by machine name: the catalogue, which every
    /// site without a type of its own reads, and the main site's templates.
    ///
    /// Not time-to-live bounded: freshness comes from the explicit insert or
    /// invalidate every write does here (with a generation bump that makes every
    /// other server reload), and from the periodic background reload
    /// (`AppState::new`'s spawned task, which calls [`ContentTypeRegistry::reload_from_db`]
    /// every [`ContentTypeRegistry::reload_interval`]) for a bump a server
    /// missed. The reload removes an entry only once it confirms the row is
    /// gone. Before B332 the cache's time to live was the reload interval, so
    /// every entry expired at about the moment the reload that would refill it
    /// was due, and between the two `list()` answered empty and `get()` said
    /// "unknown type", as the gather query registry did before B349. The one
    /// other way out is `MAX_CAPACITY` eviction, which no real site reaches.
    types: Cache<String, CachedType>,

    /// What is remembered of every stored type beside its definition, by the
    /// site that owns it (`None` for a row of `item_type`) and its name: see
    /// [`TypeFacts`]. A plain map, never a bounded cache: an evicted entry
    /// would read as "has a page" and "is content", and a site whose own type
    /// was evicted would be shown the catalogue's. Kept apart from
    /// [`ContentTypeDefinition`], which is the plugin-facing SDK type the
    /// registry caches verbatim; updated at the same points the caches are.
    facts: parking_lot::RwLock<HashMap<Owner, HashMap<String, TypeFacts>>>,

    /// Every site's own content types, by (site, machine name), the main
    /// site's copies of catalogue types included. A request reads its site's
    /// entries first and the shared `types` after, from memory, with no
    /// query; kept fresh the same way as `types`: the writes, the generation
    /// bump and the reload.
    site_types: Cache<(Uuid, String), CachedType>,

    /// How often the background task in `AppState::new` rereads the types
    /// (`CACHE_TTL_CONTENT_TYPES`).
    reload_interval: Duration,

    /// Serializes this server's writes with its reloads. A write holds it from
    /// its database write until its definition is cached; a reload holds it
    /// from reading the rows until it has applied them. Without it a reload
    /// could read the rows just before a write, then put the old definition
    /// back over the new one, or drop a type created meanwhile.
    writes: tokio::sync::Mutex<()>,

    /// Counts `types` hits and misses.
    metrics: Arc<Metrics>,

    /// The kinds of field the loaded plugins declare (B314), which the add
    /// field form accepts as `plugin:<kind>`. Set once at startup.
    field_kinds: std::sync::OnceLock<crate::content::field_kinds::FieldKinds>,
}

/// What the registry remembers of every stored type, evicted or not.
#[derive(Clone, PartialEq, Eq)]
struct TypeFacts {
    /// Whether only the main site reads it (a template).
    template: bool,
    /// Whether its items answer at their own URL, and are in the sitemap and in
    /// search (B306).
    has_page: bool,
    /// The kind of its items.
    kind: String,
}

/// A cached content type: its definition, and its rules across fields with
/// its title constraints, read from the same row (field anchored rules
/// lifted, [`crate::content::rules::TypeRules::from_settings`]), and whether
/// its items' comments are open, closed or hidden.
#[derive(Clone)]
struct CachedType {
    def: ContentTypeDefinition,
    rules: Arc<TypeRules>,
    comments: CommentMode,
    /// The type of its items' comments, as its settings name it.
    comment_type: String,
    /// A media type's source and source field; `None` for any other type.
    media: Option<crate::content::media::MediaTypeSettings>,
}

/// One edit of a field from the admin field form, applied in one write by
/// [`ContentTypeRegistry::edit_field`].
pub struct FieldEdit<'a> {
    /// The field's label.
    pub label: &'a str,
    /// Whether the field is required.
    pub required: bool,
    /// How many values it holds; `-1` for unlimited.
    pub cardinality: i32,
    /// A `CategoryReference` field's category, which must exist.
    pub category: Option<&'a str>,
    /// A `List` field's allowed values, as `(key, label)`, replacing what it
    /// held.
    pub allowed_values: Option<&'a [(String, String)]>,
    /// Other `settings` keys to set, keeping the rest.
    pub settings: &'a [(&'a str, serde_json::Value)],
    /// Whether it is to be unique: `None` leaves that as the type holds it when it is
    /// written, whatever `settings` say; `false` also stops a check of it, whenever that
    /// began; `true` as `settings` say.
    pub unique: Option<bool>,
}

/// Why a field could not be added to a content type.
///
/// The first two are things a person does at the admin screen, so both admin
/// routes turn them into a message that names what was wrong. Everything else
/// is a load or database failure and stays opaque to the user.
#[derive(Debug, thiserror::Error)]
pub enum AddFieldError {
    /// The content type already has a field with this machine name.
    ///
    /// The `Display` text is what the admin screens show, so the wording lives
    /// here rather than being written out again at each route.
    #[error("A field with machine name {field_name} already exists on this type.")]
    DuplicateFieldName {
        /// The machine name that was already taken.
        field_name: String,
    },

    /// The `field_type` string is not one the kernel knows.
    ///
    /// This used to fall through to `Text`, so a typo or a stale option in the
    /// template silently stored a field of the wrong type.
    #[error("Unknown field type: {field_type}")]
    UnknownFieldType {
        /// The unrecognised type string, as submitted.
        field_type: String,
    },

    /// A category reference field was asked for without naming its category.
    #[error("Category is required for a category reference field.")]
    CategoryRequired,

    /// A category reference field named a category that does not exist.
    #[error("Unknown category: {category}")]
    UnknownCategory {
        /// The category machine name, as submitted.
        category: String,
    },

    /// The type does not take such a field, or not this change of one.
    #[error("{problem}")]
    Refused {
        /// Why, as the form shows it.
        problem: String,
    },

    /// A comment type cannot have a field of this name: a comment, or its form,
    /// has something called so.
    #[error("{problem}")]
    NameNotForComments {
        /// What is wrong, in words.
        problem: String,
    },

    /// A comment type cannot have a field of this kind.
    #[error("{problem}")]
    TypeNotForComments {
        /// What is wrong, in words.
        problem: String,
    },

    /// Loading the content type, or writing the new field list, failed.
    #[error(transparent)]
    Other(anyhow::Error),
}

impl From<anyhow::Error> for AddFieldError {
    fn from(e: anyhow::Error) -> Self {
        if e.is::<unique_check::Busy>() {
            return Self::Refused {
                problem: unique_check::Busy.to_string(),
            };
        }
        match e.downcast::<CreateContentTypeError>() {
            Ok(CreateContentTypeError::InvalidRules { problem }) => Self::Refused { problem },
            Ok(other) => Self::Other(other.into()),
            Err(e) => Self::Other(e),
        }
    }
}

/// Why a content type could not be created.
#[derive(Debug, thiserror::Error)]
pub enum CreateContentTypeError {
    /// A row with this machine name already exists in the database.
    ///
    /// The `Display` text is what the add form shows, so the wording lives
    /// here and nowhere else.
    #[error("A content type with machine name '{machine_name}' already exists.")]
    AlreadyExists {
        /// The machine name that was already taken.
        machine_name: String,
    },

    /// The settings hold rules across fields or title constraints the
    /// type cannot hold ([`crate::content::rules::type_problems`]).
    #[error("{problem}")]
    InvalidRules {
        /// What is wrong, in words.
        problem: String,
    },

    /// `settings.comment_type` names what is no comment type.
    #[error("There is no comment type named '{name}'.")]
    UnknownCommentType {
        /// What was named.
        name: String,
    },

    /// Writing the row failed.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// The field `name` of `def`.
fn field_of<'a>(def: &'a mut ContentTypeDefinition, name: &str) -> Result<&'a mut FieldDefinition> {
    def.fields
        .iter_mut()
        .find(|f| f.field_name == name)
        .with_context(|| format!("field '{name}' not found"))
}

/// Where a write to a type opened for one goes ([`ItemType::open_for_write`]):
/// the table and the site filter. The site's own row, or on the main site a
/// template's; never a catalogue type's.
struct WriteTarget {
    table: &'static str,
    site: Option<Uuid>,
}

impl WriteTarget {
    fn of(opened: &OpenedItemType) -> Self {
        Self {
            table: match opened.site {
                Some(_) => "site_item_type",
                None => "item_type",
            },
            site: opened.site,
        }
    }

    /// The `WHERE` clause naming the row: `type` is `$1`, and the site the
    /// bind after `last_param`.
    fn filter(&self, last_param: usize) -> String {
        match self.site {
            Some(_) => format!("type = $1 AND tenant_id = ${}", last_param + 1),
            None => "type = $1".to_string(),
        }
    }
}

/// The one rule for writing into `item_type.settings`: the top-level keys of
/// the bound patch replace those keys, and every other key the row holds stays.
///
/// A column that is not an object (a bare array from an old writer, or null)
/// cannot hold keys to keep, so it is read as `{}`.
///
/// It is a SQL expression rather than Rust so that the read and the write are
/// one statement: a writer that read the column, merged in memory and wrote it
/// back could lose a key another writer stored in between. Two writers use
/// it: [`ContentTypeRegistry::update`], which owns every key but `fields`,
/// and `change_fields`, which owns `fields` alone (through
/// [`keep_records_sql`]). Plugin registration (`register_type`) merges in
/// Rust instead, holding the row's lock from its read to its write.
fn merge_settings_sql(table: &str, patch_param: &str) -> String {
    format!(
        "(CASE WHEN jsonb_typeof({table}.settings) = 'object' \
         THEN {table}.settings ELSE '{{}}'::jsonb END) || {patch_param}::jsonb"
    )
}

/// The field list a field writer stores: the bound patch's `fields` (from
/// `patch_param`, a `{"fields": [...]}` object), each field carrying the
/// record of its plugin's last declaration (`settings.declared`,
/// [`crate::content::declared`]) that the row's field of the same name holds.
///
/// The registry reads definitions without the record, so a field edit
/// writes its fields without it; this puts each back from the row as the
/// statement finds it, so an admin edit never loses what the next boot
/// compares the plugin's declaration with. A field the row lacks, or one
/// with no record, is written as given. SQL for the same reason as
/// [`merge_settings_sql`].
fn keep_records_sql(table: &str, patch_param: &str) -> String {
    format!(
        "COALESCE((SELECT jsonb_agg(CASE WHEN o.record IS NULL THEN n.field \
              ELSE n.field || jsonb_build_object('settings', \
                (CASE WHEN jsonb_typeof(n.field -> 'settings') = 'object' \
                 THEN n.field -> 'settings' ELSE '{{}}'::jsonb END) \
                || jsonb_build_object('{key}', o.record)) END ORDER BY n.ord) \
           FROM jsonb_array_elements(CASE WHEN jsonb_typeof({patch_param}::jsonb -> 'fields') = 'array' \
                THEN {patch_param}::jsonb -> 'fields' ELSE '[]'::jsonb END) \
                WITH ORDINALITY AS n(field, ord) \
           LEFT JOIN LATERAL (SELECT e.field -> 'settings' -> '{key}' AS record \
                FROM jsonb_array_elements(CASE WHEN jsonb_typeof({table}.settings -> 'fields') = 'array' \
                     THEN {table}.settings -> 'fields' ELSE '[]'::jsonb END) AS e(field) \
                WHERE e.field ->> 'field_name' = n.field ->> 'field_name' LIMIT 1) o ON true), \
         '[]'::jsonb)",
        key = declared::KEY,
    )
}

/// Map a `field_type` form value to the field type it names.
///
/// `None` for anything unrecognised: the caller refuses rather than guessing.
/// The strings are the `value` attributes of the Type select in
/// `templates/admin/field-list.html`.
fn parse_field_type(
    field_type: &str,
    kinds: &crate::content::field_kinds::FieldKinds,
) -> Option<trovato_sdk::types::FieldType> {
    if let Some(kind) = field_type.strip_prefix("plugin:") {
        // A kind of a plugin that is loaded and declared it, and no other.
        return kinds.get(kind).map(|_| FieldType::Plugin {
            kind: kind.to_string(),
        });
    }
    Some(match field_type {
        "text" => FieldType::Text { max_length: None },
        "text_long" => FieldType::TextLong,
        "integer" => FieldType::Integer,
        "float" => FieldType::Float,
        "boolean" => FieldType::Boolean,
        "date" => FieldType::Date,
        "email" => FieldType::Email,
        "record_reference" => FieldType::RecordReference(String::new()),
        // The category is filled in by `add_field_in_category`, which refuses
        // the field without one.
        "category_reference" => FieldType::CategoryReference(String::new()),
        "compound" => FieldType::Compound {
            allowed_types: vec![],
            min_items: None,
            max_items: None,
        },
        "blocks" => FieldType::Blocks,
        "page_builder" => FieldType::PageBuilder,
        "link" => FieldType::Link,
        "media" => FieldType::Media,
        "list" => FieldType::List,
        "telephone" => FieldType::Telephone,
        "datetime" => FieldType::DateTime,
        _ => return None,
    })
}

/// Name the JSON shape of a value, for diagnostics.
fn json_shape(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// The field definitions a type's stored or imported `settings` hold, as the
/// kernel reads them: an entry that does not parse is skipped, and a tile's
/// settings are marked as shared (`tile_kind::share_settings`).
pub(crate) fn definitions_of(settings: &serde_json::Value) -> Vec<FieldDefinition> {
    let mut fields: Vec<FieldDefinition> = settings
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| serde_json::from_value(d.clone()).ok())
        .collect();
    crate::content::tile_kind::share_settings(settings, &mut fields);
    fields
}

/// Refuse `settings` whose rules across fields or title constraints a type
/// with `fields` cannot hold ([`rules::type_problem`]).
fn refuse_invalid_rules(
    fields: &[FieldDefinition],
    settings: &serde_json::Value,
) -> Result<(), CreateContentTypeError> {
    match rules::type_problem(fields, settings) {
        Some(problem) => Err(CreateContentTypeError::InvalidRules { problem }),
        None => Ok(()),
    }
}

/// Resolve the title label, normalizing empty strings to None and
/// falling back to "Title" if no value is provided.
fn resolve_title_label(primary: Option<&str>, fallback: Option<&str>) -> Option<String> {
    primary
        .and_then(normalize_label)
        .or_else(|| fallback.and_then(normalize_label))
        .or_else(|| Some("Title".to_string()))
}

/// Trim a label, reading an empty one as absent.
pub(crate) fn normalize_label(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Read a type's `has_page` setting out of its stored row. A missing key, or
/// one that is not a boolean, reads as `true`.
fn has_page_of(row: &ItemType) -> bool {
    row.settings
        .get("has_page")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
}

impl ContentTypeRegistry {
    /// Create a new content type registry.
    ///
    /// `reload_interval` (`CACHE_TTL_CONTENT_TYPES`) is how often the caller's
    /// background task should call [`Self::reload_from_db`], at least
    /// one second; the registry's entries never expire on a clock.
    pub fn new(pool: PgPool, reload_interval: Duration, metrics: Arc<Metrics>) -> Self {
        Self {
            inner: Arc::new(ContentTypeRegistryInner {
                pool,
                facts: parking_lot::RwLock::new(HashMap::new()),
                // No `time_to_live` here (deliberately, see the field doc): a
                // time to live on this cache raced the very reload meant to
                // refresh it (B332).
                types: Cache::builder().max_capacity(MAX_CAPACITY).build(),
                site_types: Cache::builder().max_capacity(MAX_SITE_CAPACITY).build(),
                reload_interval: reload_interval.max(MIN_RELOAD_INTERVAL),
                writes: tokio::sync::Mutex::new(()),
                metrics,
                field_kinds: std::sync::OnceLock::new(),
            }),
        }
    }

    /// The field kinds the loaded plugins declare, as held here.
    pub fn field_kinds(&self) -> crate::content::field_kinds::FieldKinds {
        self.inner.field_kinds.get().cloned().unwrap_or_default()
    }

    /// Hold the field kinds the loaded plugins declare. Set once, at startup.
    pub fn set_field_kinds(&self, kinds: crate::content::field_kinds::FieldKinds) {
        let _ = self.inner.field_kinds.set(kinds);
    }

    /// Sync content types from plugins via tap_item_info.
    ///
    /// This calls tap_item_info on all plugins, collects the returned
    /// ContentTypeDefinitions, and merges them into the catalogue and into
    /// every site's copy. Returns what each plugin declares and the kernel
    /// registered, by the plugin's name.
    pub async fn sync_from_plugins(
        &self,
        dispatcher: &TapDispatcher,
    ) -> Result<Vec<(String, ContentTypeDefinition)>> {
        use crate::tap::{RequestState, UserContext};

        info!("syncing content types from plugins");

        // Create a minimal request state for tap invocation
        let state = RequestState::without_services(UserContext::anonymous());

        // Invoke tap_item_info on all plugins
        let results = dispatcher.dispatch("tap_item_info", "{}", state).await;

        let mut declared = Vec::new();

        for result in results {
            // Parse the JSON as Vec<ContentTypeDefinition>
            match serde_json::from_str::<Vec<ContentTypeDefinition>>(&result.output) {
                Ok(definitions) => {
                    for def in definitions {
                        match self.register_when_free(&def, &result.plugin_name).await {
                            Ok(true) => declared.push((result.plugin_name.clone(), def)),
                            // The name is an operator's type, which the plugin
                            // leaves alone: its declaration says nothing of it.
                            Ok(false) => {}
                            Err(e) => warn!(
                                plugin = %result.plugin_name,
                                type_name = %def.machine_name,
                                error = %e,
                                "failed to register content type"
                            ),
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        plugin = %result.plugin_name,
                        error = %e,
                        "failed to parse tap_item_info response"
                    );
                }
            }
        }

        // Also load the types nobody declared from the database.
        for shared in ItemType::list_shared(&self.inner.pool).await? {
            self.cache_row(&shared.item_type, None, shared.template);
        }
        for owned in ItemType::list_site_owned(&self.inner.pool, None).await? {
            self.cache_row(&owned.item_type, Some(owned.tenant_id), false);
        }

        info!(count = declared.len(), "content types synced from plugins");
        Ok(declared)
    }

    /// [`Self::register_type`], tried again for a while when items of the type are being
    /// saved: nobody is there at boot to do it.
    async fn register_when_free(
        &self,
        def: &ContentTypeDefinition,
        plugin_name: &str,
    ) -> Result<bool> {
        const TRIES: u64 = 5;
        let mut tried = 0;
        loop {
            tried += 1;
            let registered = self.register_type(def, plugin_name).await;
            match registered.map_err(unique_check::told_busy) {
                Err(e) if e.is::<unique_check::Busy>() && tried < TRIES => {
                    tokio::time::sleep(std::time::Duration::from_millis(200 * tried)).await;
                }
                registered => return registered,
            }
        }
    }

    /// Register a content type definition from a plugin.
    ///
    /// Runs on every boot, so it must leave what an admin saved alone. The
    /// declaration is merged into the stored type setting by setting
    /// ([`crate::content::declared`]): a setting still equal to what the
    /// plugin declared last takes the new declaration, and one an
    /// administrator changed stays; so do the type's label, description and
    /// title label. Every other settings key, and every field the plugin does
    /// not declare, stays. The row is read and written in one transaction
    /// holding its lock, so a concurrent admin write waits and is applied
    /// after, never lost. The first boot after this rule arrived has no record
    /// of the last declaration: each setting that differs from the plugin's
    /// is kept and logged here once.
    ///
    /// The merge runs for the catalogue's row and for each site's copy that is
    /// still the plugin's, so a field a plugin adds reaches a site that changed
    /// the type, beside its changes, and one that did not. A copy the
    /// declaration cannot be merged into stays as it is, and is logged.
    ///
    /// A name the main site had given a type of its own becomes the
    /// catalogue's: the main site keeps its type as its own copy.
    ///
    /// `false`, writing nothing, when the name is an operator's type that this
    /// plugin leaves alone.
    async fn register_type(&self, def: &ContentTypeDefinition, plugin_name: &str) -> Result<bool> {
        // A declaration the kernel cannot hold is refused whole, as the admin
        // field form and a config import refuse it, rather than registered
        // with a field its forms would lose on every save.
        for field in &def.fields {
            if let Some(problem) = crate::content::field_values::field_definition_problem(field) {
                anyhow::bail!("field '{}': {problem}", field.field_name);
            }
        }
        // So is one whose fields anchor a rule the type cannot hold: a rule
        // naming a field the plugin does not declare, a comparison across
        // kinds, a `required_when` on a field a `visible_when` can hide.
        if let Some(problem) = rules::type_problem(&def.fields, &serde_json::json!({})) {
            anyhow::bail!("{problem}");
        }
        // A stock Landing page is an install default. Existing sites may
        // already use this machine name for an unrelated content model.
        if plugin_name == crate::plugin::names::PAGE_BUILDER
            && let Some(row) = ItemType::find_shared(&self.inner.pool, &def.machine_name).await?
            && row.item_type.plugin != plugin_name
        {
            return Ok(false);
        }

        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start the plugin type write")?;
        ItemType::wait_for_site_deletions(&mut tx).await?;
        unique_check::may_start(&mut tx, unique_check::Writer::Keep).await?;
        let mut stored = ItemType::lock_shared(&mut tx, &def.machine_name).await?;
        if stored.is_none() {
            let input = CreateItemType {
                kind: "content".to_string(),
                type_name: def.machine_name.clone(),
                label: def.label.clone(),
                description: Some(def.description.clone()),
                has_title: Some(true),
                title_label: def.title_label.as_deref().and_then(normalize_label),
                plugin: plugin_name.to_string(),
                // The canonical `{"fields": [...]}` object, each field with
                // the record of its declaration.
                settings: Some(declared::new_type_settings(def)),
            };
            if let Some(row) = ItemType::insert_plugin_declared(&mut tx, input).await? {
                tx.commit()
                    .await
                    .context("failed to commit the plugin type write")?;
                self.cache_row(&row, None, false);
                info!(type_name = %def.machine_name, "registered content type");
                return Ok(true);
            }
            // Another server's boot wrote it first: merge into its row.
            stored = ItemType::lock_shared(&mut tx, &def.machine_name).await?;
        }
        let stored = stored.with_context(|| {
            format!(
                "item type '{}' was neither stored nor written",
                def.machine_name
            )
        })?;
        if stored.item_type.kind != crate::content::kind::CONTENT_KIND {
            anyhow::bail!(
                "item type '{}' exists with a kind other than content, so a plugin cannot declare it",
                def.machine_name
            );
        }
        let mut shared = stored.item_type;
        let was_template = stored.template;
        if was_template {
            shared =
                ItemType::template_into_catalogue_in(&mut tx, &def.machine_name, plugin_name, def)
                    .await?;
        }

        // Before the first write, which may take `item_unique:<type>` alone: a new item of a
        // site holds the site's row and waits for that.
        // Under the kernel's name a site's row may be one it wrote itself.
        let copies = if shared.plugin == crate::plugin::names::CORE {
            Vec::new()
        } else {
            ItemType::lock_copies(&mut tx, &def.machine_name, &shared.plugin).await?
        };
        let mut written = vec![(
            None,
            Self::merge_declaration(&mut tx, def, &shared, None).await?,
        )];
        for copy in copies {
            let site = Some(copy.tenant_id);
            let row = Self::merge_declaration(&mut tx, def, &copy.item_type, site).await?;
            written.push((site, row));
        }
        tx.commit()
            .await
            .context("failed to commit the plugin type write")?;

        // Cache the rows as the database now holds them, not the declaration:
        // each also carries the fields and settings an admin set.
        for (site, row) in &written {
            self.cache_row(row, *site, false);
        }

        info!(type_name = %def.machine_name, "registered content type");
        Ok(true)
    }

    /// Merge the declaration `def` into one stored row in `conn`'s transaction:
    /// the catalogue's, or `site`'s copy. A copy the declaration cannot be
    /// merged into, or changes nothing in, is answered as it stands.
    async fn merge_declaration(
        conn: &mut sqlx::PgConnection,
        def: &ContentTypeDefinition,
        row: &ItemType,
        site: Option<Uuid>,
    ) -> Result<ItemType> {
        let merge = declared::merge_type(
            declared::Stored {
                label: &row.label,
                description: row.description.as_deref(),
                title_label: row.title_label.as_deref(),
                settings: &row.settings,
            },
            def,
            crate::content::field_values::field_definition_problem,
        );
        for (field, why) in &merge.refused {
            warn!(
                type_name = %def.machine_name,
                field = %field,
                problem = %why,
                "the plugin's declaration and an administrator's settings of a field cannot be \
                 held together; the field keeps its stored definition"
            );
        }
        for (field, setting) in &merge.assumed {
            warn!(
                type_name = %def.machine_name,
                field = field.as_deref().unwrap_or("(the type)"),
                setting = %setting,
                "no record of the plugin's last declaration: a stored setting that differs from \
                 the plugin's is taken as an administrator's and kept"
            );
        }
        let mut settings = match &row.settings {
            serde_json::Value::Object(object) => object.clone(),
            _ => serde_json::Map::new(),
        };
        settings.insert("fields".to_string(), serde_json::Value::Array(merge.fields));
        settings.insert(declared::KEY.to_string(), merge.record);
        let settings = serde_json::Value::Object(settings);
        // The merged type still holds its rules: a field an administrator
        // made hidden cannot meet a rule the plugin now requires it by.
        if let Some(problem) = rules::type_problem(&definitions_of(&settings), &settings) {
            let Some(site) = site else {
                anyhow::bail!("{problem}");
            };
            warn!(
                type_name = %def.machine_name,
                %site,
                problem = %problem,
                "the plugin's declaration cannot be merged into a site's own copy of the type, \
                 which stays as it is"
            );
            return Ok(row.clone());
        }
        let title_label = merge.title_label.as_deref().and_then(normalize_label);
        if site.is_some()
            && row.settings == settings
            && row.label == merge.label
            && row.description == merge.description
            && (title_label.is_none() || row.title_label == title_label)
        {
            return Ok(row.clone());
        }
        ItemType::write_plugin_merge(
            conn,
            &def.machine_name,
            site,
            &merge.label,
            merge.description.as_deref(),
            title_label.as_deref(),
            &settings,
        )
        .await
    }

    /// Parse field definitions from the canonical `{"fields": [...]}` settings
    /// object.
    ///
    /// Returning an empty `Vec` for a shape this cannot read is what let a
    /// writer/reader disagreement go unnoticed: a content type with no fields
    /// and a content type whose fields could not be parsed looked identical,
    /// in the admin form and in required-field validation alike. An
    /// unreadable shape is now logged rather than passed off as "no fields".
    fn parse_fields_from_settings(
        &self,
        type_name: &str,
        settings: &serde_json::Value,
    ) -> Vec<FieldDefinition> {
        let Some(obj) = settings.as_object() else {
            warn!(
                type_name = %type_name,
                shape = %json_shape(settings),
                "item_type.settings is not an object; reading it as having no fields"
            );
            return Vec::new();
        };

        // No "fields" key is legitimate: a type that declares none.
        let Some(raw) = obj.get("fields") else {
            return Vec::new();
        };

        match serde_json::from_value::<Vec<FieldDefinition>>(raw.clone()) {
            // The record of a plugin's last declaration is the registry's
            // bookkeeping: no definition read from here carries it, so it never
            // reaches a form, a template or the JSON API
            // ([`crate::content::declared`]).
            Ok(mut fields) => {
                for field in &mut fields {
                    if let Some(settings) = field.settings.as_object_mut() {
                        settings.remove(declared::KEY);
                    }
                }
                crate::content::tile_kind::share_settings(settings, &mut fields);
                fields
            }
            Err(e) => {
                warn!(
                    type_name = %type_name,
                    error = %e,
                    "failed to parse item_type.settings fields; reading it as having no fields"
                );
                Vec::new()
            }
        }
    }

    /// How often the background task in `AppState::new` calls
    /// [`Self::reload_from_db`].
    pub fn reload_interval(&self) -> Duration {
        self.inner.reload_interval
    }

    /// Reload all content types from the database into cache.
    ///
    /// Called periodically by the background reload task, and on another
    /// server's generation bump, so that external database changes become
    /// visible. With no time to live on the cache, this is the only thing that
    /// drops a type deleted behind this server's back.
    pub async fn reload_from_db(&self) -> Result<()> {
        let _reload = self.inner.writes.lock().await;
        // Every row of both tables, whatever the current scope: the reload is
        // the server's, not a request's.
        let shared = ItemType::list_shared(&self.inner.pool).await?;
        let owned = ItemType::list_site_owned(&self.inner.pool, None).await?;
        let mut stored: HashSet<(Owner, String)> = HashSet::new();
        for row in &shared {
            self.cache_row(&row.item_type, None, row.template);
            stored.insert((None, row.item_type.type_name.clone()));
        }
        for row in &owned {
            self.cache_row(&row.item_type, Some(row.tenant_id), false);
            stored.insert((Some(row.tenant_id), row.item_type.type_name.clone()));
        }
        // A type deleted elsewhere (an import) leaves this server too. Every type,
        // a plugin's included, is a row, so the rows are the whole list.
        self.forget_all_but(&stored, |_owner| true);
        Ok(())
    }

    /// [`Self::reload_from_db`] for the types `site` owns alone: what another
    /// server's bump of that site's types runs. No other site's entry is read
    /// or dropped.
    pub async fn reload_site(&self, site: Uuid) -> Result<()> {
        let _reload = self.inner.writes.lock().await;
        let owned = ItemType::list_site_owned(&self.inner.pool, Some(site)).await?;
        let mut stored: HashSet<(Owner, String)> = HashSet::new();
        for row in &owned {
            self.cache_row(&row.item_type, Some(site), false);
            stored.insert((Some(site), row.item_type.type_name.clone()));
        }
        self.forget_all_but(&stored, |owner| owner == Some(site));
        Ok(())
    }

    /// Forget every type of an owner `of` names that `stored` does not list.
    fn forget_all_but(&self, stored: &HashSet<(Owner, String)>, of: impl Fn(Owner) -> bool) {
        let known: Vec<(Owner, String)> = self
            .inner
            .facts
            .read()
            .iter()
            .filter(|(owner, _)| of(**owner))
            .flat_map(|(owner, types)| types.keys().map(|name| (*owner, name.clone())))
            .collect();
        for (owner, name) in known {
            if !stored.contains(&(owner, name.clone())) {
                self.forget(owner, &name);
            }
        }
    }

    /// Drop everything held of `owner`'s type `type_name`, whose row is gone.
    fn forget(&self, owner: Owner, type_name: &str) {
        match owner {
            Some(site) => self
                .inner
                .site_types
                .invalidate(&(site, type_name.to_string())),
            None => self.inner.types.invalidate(type_name),
        }
        let mut facts = self.inner.facts.write();
        if let Some(types) = facts.get_mut(&owner) {
            types.remove(type_name);
            if types.is_empty() {
                facts.remove(&owner);
            }
        }
    }

    /// Whose type of the name `type_name` the request's site reads, with what
    /// is remembered of it: the site's own, else the shared one, a template on
    /// the main site alone. `None` for a type not known here.
    fn known(&self, type_name: &str) -> Option<(Owner, TypeFacts)> {
        let tenant = crate::tenant_scope::write_tenant();
        let facts = self.inner.facts.read();
        let of = |owner: Owner| facts.get(&owner).and_then(|types| types.get(type_name));
        if let Some(own) = of(Some(tenant)) {
            return Some((Some(tenant), own.clone()));
        }
        of(None)
            .filter(|shared| !shared.template || tenant == DEFAULT_TENANT_ID)
            .map(|shared| (None, shared.clone()))
    }

    /// Whether items of `type_name` answer at their own URL, are in the
    /// sitemap and in search. A type not cached (a name nobody asked about
    /// yet, or one that does not exist) reads as `true`: a missing key is "on"
    /// (B306).
    pub fn has_page(&self, type_name: &str) -> bool {
        self.known(type_name)
            .is_none_or(|(_, facts)| facts.has_page)
    }

    /// The comment types the request's site has, by label: what an admin gives
    /// fields to and a content type names for its comments. [`Self::list`] has
    /// none of them. Whoever leaves out what a viewer may not see asks this for
    /// the fields there are, so a type the cache dropped is read again and one
    /// that cannot be read is an error, never a type less.
    ///
    /// # Errors
    ///
    /// When a type is not cached and cannot be loaded.
    pub async fn comment_types(&self) -> Result<Vec<ContentTypeDefinition>> {
        let mut types = Vec::new();
        for name in self.names_where(|facts| facts.kind == crate::content::kind::COMMENT_KIND) {
            types.extend(self.get_or_load(&name).await?);
        }
        types.sort_by_cached_key(|t| (t.label.to_lowercase(), t.machine_name.clone()));
        Ok(types)
    }

    /// The names of the types the request's site reads whose facts `wanted`
    /// takes, each once: a type of its own stands for the shared one, and a
    /// template is the main site's alone.
    fn names_where(&self, wanted: impl Fn(&TypeFacts) -> bool) -> Vec<String> {
        let tenant = crate::tenant_scope::write_tenant();
        let facts = self.inner.facts.read();
        let own = facts.get(&Some(tenant));
        let shared = facts.get(&None).into_iter().flatten().filter(|(name, f)| {
            (!f.template || tenant == DEFAULT_TENANT_ID)
                && !own.is_some_and(|own| own.contains_key(*name))
        });
        own.into_iter()
            .flatten()
            .chain(shared)
            .filter(|(_name, f)| wanted(f))
            .map(|(name, _f)| name.clone())
            .collect()
    }

    /// The kind name of a type's items: `content` for a type that is not known.
    pub fn kind_of(&self, type_name: &str) -> String {
        self.known(type_name).map_or_else(
            || crate::content::kind::CONTENT_KIND.to_string(),
            |(_, facts)| facts.kind,
        )
    }

    /// Whether the request's site has a type of its own named `type_name`: one
    /// it wrote, or its copy of a catalogue type.
    pub fn is_own(&self, type_name: &str) -> bool {
        self.known(type_name)
            .is_some_and(|(owner, facts)| owner.is_some() || facts.template)
    }

    /// Whether the request's site changed the shipped type `type_name`: it has a
    /// copy of one it can put back ([`Self::restore`]).
    pub fn is_changed(&self, type_name: &str) -> bool {
        let site = crate::tenant_scope::write_tenant();
        let facts = self.inner.facts.read();
        let of = |owner: Owner| facts.get(&owner).and_then(|types| types.get(type_name));
        let main = site == crate::models::tenant::DEFAULT_TENANT_ID;
        match (of(Some(site)), of(None)) {
            (Some(own), Some(shared)) => (!shared.template || main) && own.kind == shared.kind,
            _ => false,
        }
    }

    /// Get a content type by machine name (sync, cache-only).
    pub fn get(&self, type_name: &str) -> Option<ContentTypeDefinition> {
        self.inner
            .metrics
            .cache_lookup(CacheName::ContentType, self.cached(type_name))
    }

    /// The cached definition the request's site reads: its own type first,
    /// then the shared one; another site's is never looked at.
    fn cached(&self, type_name: &str) -> Option<ContentTypeDefinition> {
        self.cached_type(type_name).map(|c| c.def)
    }

    /// [`Self::cached`] with the type's rules.
    fn cached_type(&self, type_name: &str) -> Option<CachedType> {
        match self.known(type_name)? {
            // Evicted, it is loaded again, never answered by the shared type.
            (Some(site), _) => self.inner.site_types.get(&(site, type_name.to_string())),
            (None, _) => self.inner.types.get(type_name),
        }
    }

    /// The fields of `type_name`, as [`Self::get`] gives them, for the overlay
    /// of a translation, which belongs to a read that has counted its own look
    /// at the type. None for a type that is not cached.
    pub(crate) fn cached_fields(&self, type_name: &str) -> Vec<FieldDefinition> {
        self.cached(type_name).map(|t| t.fields).unwrap_or_default()
    }

    /// What a translation does not hold whole of the items of `type_name`, or
    /// of each type, by type name; a type that has no such field left out.
    pub(crate) fn translated_parts(&self, type_name: Option<&str>) -> BTreeMap<String, Parts> {
        let types = match type_name {
            Some(name) => self.cached(name).into_iter().collect(),
            None => self.list(),
        };
        types
            .into_iter()
            .map(|t| (t.machine_name, Parts::of(&t.fields)))
            .filter(|(_, parts)| *parts != Parts::default())
            .collect()
    }

    /// The rules across fields and title constraints of `type_name`, as the
    /// request's site sees it: the type's `settings.rules` with the rules its
    /// fields anchor (a plugin's `FieldDefinition::rule`) lifted in, and its
    /// `settings.title_constraints`. Loaded from the database on a cache
    /// miss.
    ///
    /// # Errors
    ///
    /// When there is no such type, or the load fails.
    pub async fn rules_of(&self, type_name: &str) -> Result<Arc<TypeRules>> {
        if self.get_or_load(type_name).await?.is_none() {
            anyhow::bail!("content type '{type_name}' not found");
        }
        Ok(self
            .cached_type(type_name)
            .map(|c| c.rules)
            .unwrap_or_default())
    }

    /// [`Self::rules_of`] from the cache alone: no rules for a type not
    /// cached.
    pub fn cached_rules(&self, type_name: &str) -> Arc<TypeRules> {
        self.cached_type(type_name)
            .map(|c| c.rules)
            .unwrap_or_default()
    }

    /// Whether the comments of `type_name`'s items are open, closed or
    /// hidden, from the cache alone and without counting a lookup: a listing
    /// asks for each row it draws. Open for a type not cached, as for a type
    /// that says nothing.
    pub fn cached_comment_mode(&self, type_name: &str) -> CommentMode {
        self.cached_type(type_name)
            .map(|c| c.comments)
            .unwrap_or_default()
    }

    /// The type a new comment on an item of `type_name` is of: what its settings
    /// name, else the kernel's own, as for a type that is not there.
    pub async fn comment_type_of(&self, type_name: &str) -> String {
        if let Err(e) = self.get_or_load(type_name).await {
            tracing::warn!(error = %e, type_name, "failed to read a type for its comments");
        }
        self.cached_type(type_name)
            .map_or_else(|| COMMENT_TYPE.to_string(), |c| c.comment_type)
    }

    /// Every media type the request sees, by label, with its source and source
    /// field when its settings name them.
    pub fn media_types(
        &self,
    ) -> Vec<(
        ContentTypeDefinition,
        Option<crate::content::media::MediaTypeSettings>,
    )> {
        let mut types: Vec<_> = self
            .list()
            .into_iter()
            .filter(|t| self.kind_of(&t.machine_name) == crate::content::kind::MEDIA_KIND)
            .map(|t| {
                let media = self.cached_type(&t.machine_name).and_then(|c| c.media);
                (t, media)
            })
            .collect();
        types.sort_by_cached_key(|(t, _)| (t.label.to_lowercase(), t.machine_name.clone()));
        types
    }

    /// Those of `names` that are no field of `type_name`, the type of a comment or a
    /// profile; none for a type of another kind, whose items show what they hold
    /// whether or not a field says so. A comment or a profile holds the values of a
    /// field that was deleted from its type, and with the field went the rules on who
    /// may see them. Read as [`Self::limited_fields`] is; of a type that cannot be read
    /// every name is one, but those the kernel gives each of the kind.
    pub(crate) async fn undeclared_on(&self, type_name: &str, names: &[String]) -> Vec<String> {
        use crate::content::kind::{COMMENT_KIND, PROFILE_KIND};
        let of_the_kernel: fn(&str) -> bool = match self.kind_of(type_name) {
            kind if kind == COMMENT_KIND => |name| comment_fields::OWN.contains(&name),
            kind if kind == PROFILE_KIND => crate::content::profile_kind::is_the_kernels,
            _ => return Vec::new(),
        };
        let def = match self.cached(type_name) {
            Some(cached) => Some(cached),
            None => self.get_or_load(type_name).await.unwrap_or_else(|e| {
                warn!(error = %e, type_name, "type unreadable; its added fields withheld");
                None
            }),
        };
        let declared = |name: &String| {
            of_the_kernel(name)
                || def
                    .iter()
                    .flat_map(|d| &d.fields)
                    .any(|f| f.field_name == *name)
        };
        names.iter().filter(|n| !declared(n)).cloned().collect()
    }

    /// The fields of a type whose `operation` is limited, read from the loaded
    /// definition without counting a cache lookup: the field access decision
    /// asks on every read, and a page must not gain a lookup for it (B531).
    /// A type evicted from the cache is loaded again, never read as open; an
    /// error loading it is the caller's to treat as closed.
    pub async fn limited_fields(&self, type_name: &str, operation: &str) -> Result<Vec<String>> {
        let def = match self.cached(type_name) {
            Some(cached) => cached,
            None => match self.get_or_load(type_name).await? {
                Some(def) => def,
                None => return Ok(Vec::new()),
            },
        };
        Ok(def
            .fields
            .into_iter()
            .filter(|f| {
                crate::content::field_limits::FieldLimits::from_settings(&f.settings)
                    .limits(operation)
            })
            .map(|f| f.field_name)
            .collect())
    }

    /// The fields of the site's profile type whose visibility opens them to `viewer` in
    /// somebody else's profile, read as [`Self::limited_fields`] reads the limits: from
    /// the loaded definition, without counting a lookup.
    pub(crate) async fn open_profile_fields(
        &self,
        viewer: &crate::tap::UserContext,
    ) -> Result<HashSet<String>> {
        let name = crate::content::kind::PROFILE_TYPE;
        let def = match self.cached(name) {
            Some(cached) => Some(cached),
            None => self.get_or_load(name).await?,
        };
        Ok(def.map_or_else(HashSet::new, |def| {
            crate::content::profile_kind::open_to(&def.fields, viewer)
        }))
    }

    /// Get a content type by machine name with DB fallback on cache miss.
    pub async fn get_or_load(&self, type_name: &str) -> Result<Option<ContentTypeDefinition>> {
        if let Some(def) = self.get(type_name) {
            return Ok(Some(def));
        }

        // Cache miss: load from the database, holding `writes` so a reload
        // cannot drop a type deleted elsewhere between this read and the
        // insert below, which would put the deleted type back until the next
        // reload. No caller holds `writes` here.
        let _load = self.inner.writes.lock().await;
        // A preceding load or write may have filled the cache while we waited.
        if let Some(def) = self.cached(type_name) {
            return Ok(Some(def));
        }
        let tenant = crate::tenant_scope::write_tenant();
        let found = ItemType::find_with_owner(&self.inner.pool, tenant, type_name).await?;
        let Some(found) = found else {
            return Ok(None);
        };
        let def = self.definition_from_row(&found.item_type);
        let owner = found.own.then_some(tenant);
        self.cache_row(&found.item_type, owner, found.template);
        Ok(Some(def))
    }

    /// Get a content type by machine name (async version for API compatibility).
    pub async fn get_async(&self, type_name: &str) -> Option<ContentTypeDefinition> {
        self.get(type_name)
    }

    /// List all content types of the request's site, each name once: every type
    /// an editor makes items of. The
    /// comment type is none, nor are the tag, menu link and translation types,
    /// nor a tile type (BG15 part 13), drawn in regions; each is found by its
    /// name ([`Self::get`]).
    ///
    /// By label, then machine name: the order of every list made of it, on
    /// every server and after every start.
    pub fn list(&self) -> Vec<ContentTypeDefinition> {
        let names = self.names_where(|facts| {
            !crate::content::kind::is_kernels_own(&facts.kind)
                && facts.kind != crate::content::kind::TILE_KIND
        });
        let mut types: Vec<ContentTypeDefinition> =
            names.iter().filter_map(|name| self.cached(name)).collect();
        types.sort_by_cached_key(|t| (t.label.to_lowercase(), t.machine_name.clone()));
        types
    }

    /// The types of [`Self::list`] `user` may create an item of, as
    /// [`crate::content::ItemService::may_create_type`] decides it: what every
    /// list that offers to add content shows.
    pub fn creatable_by(&self, user: &crate::tap::UserContext) -> Vec<ContentTypeDefinition> {
        let media = crate::access::media::may_create_media(&crate::access::ViewerFacts::of(user));
        self.list()
            .into_iter()
            .filter(|t| {
                if self.kind_of(&t.machine_name) == crate::content::kind::MEDIA_KIND {
                    media
                } else {
                    user.can(&crate::content::type_permissions::create_permission(
                        &t.machine_name,
                    ))
                }
            })
            .collect()
    }

    /// List all content types (async version for API compatibility).
    pub async fn list_all(&self) -> Vec<ContentTypeDefinition> {
        self.list()
    }

    /// Build the cached definition from a row as the database holds it.
    fn definition_from_row(&self, row: &ItemType) -> ContentTypeDefinition {
        ContentTypeDefinition {
            machine_name: row.type_name.clone(),
            label: row.label.clone(),
            description: row.description.clone().unwrap_or_default(),
            title_label: row.title_label.clone(),
            fields: self.parse_fields_from_settings(&row.type_name, &row.settings),
        }
    }

    /// Cache `owner`'s type as `row` holds it, `template` when only the main
    /// site reads it.
    fn cache_row(&self, row: &ItemType, owner: Owner, template: bool) {
        self.inner.facts.write().entry(owner).or_default().insert(
            row.type_name.clone(),
            TypeFacts {
                template,
                has_page: has_page_of(row),
                kind: row.kind.clone(),
            },
        );
        let def = self.definition_from_row(row);
        let rules = Arc::new(TypeRules::from_settings(
            &row.type_name,
            &row.settings,
            &def.fields,
            row.title_label.as_deref(),
        ));
        let def = CachedType {
            def,
            rules,
            comments: CommentSettings::of(Some(&row.settings)).mode,
            comment_type: comment_fields::type_of(Some(&row.settings)).to_string(),
            media: crate::content::media::MediaTypeSettings::of(&row.settings),
        };
        match owner {
            Some(site) => self
                .inner
                .site_types
                .insert((site, row.type_name.clone()), def),
            None => self.inner.types.insert(row.type_name.clone(), def),
        }
    }

    /// Cache the definition a write just returned, and tell every other
    /// server: of a site's own type to read that site's types again, of a shared
    /// one all of them. Call it after the write commits.
    fn cache_written(&self, row: &ItemType, owner: Owner, template: bool) {
        self.cache_row(row, owner, template);
        Self::announce(owner);
    }

    /// Tell every server, this one included, that a type of `owner` changed.
    fn announce(owner: Owner) {
        use crate::cache::generation::{CacheKind, bump, bump_tenant};
        match owner {
            Some(site) => bump_tenant(CacheKind::ContentTypes, site),
            None => bump(CacheKind::ContentTypes),
        }
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
    }

    /// Put the shipped type `machine_name` back on the request's site
    /// ([`ItemType::restore`]): the fields it lost, `None` when the site had not
    /// changed it. Its items keep every value they hold. The permissions of those
    /// fields are gone, so the caller drops the permission cache.
    pub async fn restore(&self, machine_name: &str) -> Result<Option<Vec<String>>> {
        // Held from the write to the cache update; see `writes`.
        let _write = self.inner.writes.lock().await;
        let Some(lost) = ItemType::restore(&self.inner.pool, machine_name).await? else {
            return Ok(None);
        };
        let owner = Some(crate::tenant_scope::write_tenant());
        self.forget(owner, machine_name);
        Self::announce(owner);
        info!(type_name = %machine_name, "content type put back as shipped");
        Ok(Some(lost))
    }

    /// The row input `create` and `replace` both write.
    fn core_type_input(
        machine_name: &str,
        label: &str,
        description: Option<&str>,
        settings: serde_json::Value,
        kind: String,
    ) -> CreateItemType {
        CreateItemType {
            type_name: machine_name.to_string(),
            label: label.to_string(),
            description: description.map(|s| s.to_string()),
            has_title: Some(true),
            title_label: resolve_title_label(
                settings.get("title_label").and_then(|v| v.as_str()),
                None,
            ),
            plugin: crate::plugin::names::CORE.to_string(),
            settings: Some(settings),
            kind,
        }
    }

    /// Create a new content type: a site's own on its host, a template on the
    /// main site, which a new site gets a copy of.
    ///
    /// Refuses a machine name that already has a row, with
    /// [`CreateContentTypeError::AlreadyExists`]. The database decides, so a
    /// row this process has not cached yet (written by a second server, or by
    /// a config import before the next reload) is refused rather than
    /// overwritten. To overwrite on purpose, use [`Self::replace`].
    pub async fn create(
        &self,
        machine_name: &str,
        label: &str,
        description: Option<&str>,
        settings: serde_json::Value,
    ) -> Result<(), CreateContentTypeError> {
        self.refuse_unknown_comment_type(&settings).await?;
        self.create_of_kind(
            machine_name,
            label,
            description,
            settings,
            crate::content::kind::CONTENT_KIND,
        )
        .await
    }

    /// Create a new comment type: the fields every comment has
    /// ([`comment_fields::base_settings`]), to which a site adds its own.
    ///
    /// # Errors
    ///
    /// As [`Self::create`].
    pub async fn create_comment_type(
        &self,
        machine_name: &str,
        label: &str,
        description: Option<&str>,
    ) -> Result<(), CreateContentTypeError> {
        self.create_of_kind(
            machine_name,
            label,
            description,
            comment_fields::base_settings(),
            crate::content::kind::COMMENT_KIND,
        )
        .await
    }

    /// Refuse `settings` whose `comment_type` is no comment type of the request's
    /// site. The kernel's own, and an empty name, which means it, always are.
    async fn refuse_unknown_comment_type(
        &self,
        settings: &serde_json::Value,
    ) -> Result<(), CreateContentTypeError> {
        let named = match settings.get(comment_fields::COMMENT_TYPE_SETTING) {
            None | Some(serde_json::Value::Null) => return Ok(()),
            Some(serde_json::Value::String(_)) => comment_fields::type_of(Some(settings)),
            Some(other) => {
                return Err(CreateContentTypeError::UnknownCommentType {
                    name: other.to_string(),
                });
            }
        };
        if named == COMMENT_TYPE {
            return Ok(());
        }
        let found = ItemType::find_by_type(&self.inner.pool, named).await?;
        if found.is_some_and(|row| row.kind == crate::content::kind::COMMENT_KIND) {
            return Ok(());
        }
        Err(CreateContentTypeError::UnknownCommentType {
            name: named.to_string(),
        })
    }

    /// Write a new type of `kind`.
    async fn create_of_kind(
        &self,
        machine_name: &str,
        label: &str,
        description: Option<&str>,
        settings: serde_json::Value,
        kind: &str,
    ) -> Result<(), CreateContentTypeError> {
        refuse_invalid_rules(&definitions_of(&settings), &settings)?;
        let input =
            Self::core_type_input(machine_name, label, description, settings, kind.to_string());

        // Held from the write to the cache update; see `writes`.
        let _write = self.inner.writes.lock().await;
        let Some(row) = ItemType::insert_if_absent(&self.inner.pool, input).await? else {
            return Err(CreateContentTypeError::AlreadyExists {
                machine_name: machine_name.to_string(),
            });
        };

        let site = crate::tenant_scope::site_host_tenant();
        self.cache_written(&row, site, site.is_none());
        info!(type_name = %machine_name, "content type created");
        Ok(())
    }

    /// Write a whole content type definition, creating the row or
    /// overwriting every column of an existing one, `settings` included.
    ///
    /// A fixture and import tool: whatever fields and settings the row held
    /// before are gone afterwards, replaced by `settings` as given. Tests use
    /// it to put a shared type into a known shape at the start of each run: it
    /// writes the row of `item_type` itself outside a site's host, where every
    /// other write leaves the catalogue alone.
    /// Admin forms must not: adding a type goes through [`Self::create`], and
    /// editing one through [`Self::update`].
    pub async fn replace(
        &self,
        machine_name: &str,
        label: &str,
        description: Option<&str>,
        settings: serde_json::Value,
    ) -> Result<()> {
        refuse_invalid_rules(&definitions_of(&settings), &settings)?;
        self.refuse_unknown_comment_type(&settings).await?;
        // Held from the write to the cache update; see `writes`.
        let _write = self.inner.writes.lock().await;
        // A type keeps its kind: replacing its definition never changes it, so
        // the statement leaves the stored kind alone (a new type is content).
        let input = Self::core_type_input(
            machine_name,
            label,
            description,
            settings,
            "content".to_string(),
        );
        let row = ItemType::upsert_keeping_kind(&self.inner.pool, input).await?;
        let site = crate::tenant_scope::site_host_tenant();
        let template = site.is_none()
            && ItemType::find_shared(&self.inner.pool, machine_name)
                .await?
                .is_some_and(|shared| shared.template);

        self.cache_written(&row, site, template);
        info!(type_name = %machine_name, "content type replaced");
        Ok(())
    }

    /// Update an existing content type's label, description and settings.
    ///
    /// `settings` is merged into the row's current settings key by key, by
    /// the rule in `merge_settings_sql`; any key it does not name stays as
    /// it is. A `fields` key in `settings` is ignored: the field list belongs
    /// to `add_field`, `update_field` and `delete_field`. This used to write
    /// `settings` over the whole column, so saving the edit form deleted every
    /// field the type declared, and the cache, rebuilt from the previous cache
    /// entry, hid the loss until the next reload from the database.
    ///
    /// The type of a site's profiles is refused moderation
    /// (`profile_kind::refuse_moderation`).
    pub async fn update(
        &self,
        machine_name: &str,
        label: &str,
        description: Option<&str>,
        settings: serde_json::Value,
    ) -> Result<()> {
        let serde_json::Value::Object(mut patch) = settings else {
            anyhow::bail!(
                "settings for content type '{machine_name}' must be an object, got {}",
                json_shape(&settings)
            );
        };
        patch.remove("fields");
        let settings = serde_json::Value::Object(patch);
        self.refuse_unknown_comment_type(&settings).await?;
        let serde_json::Value::Object(patch) = settings else {
            return Ok(());
        };

        // Held from the check to the cache update; see `writes`.
        let _write = self.inner.writes.lock().await;

        // New rules or title constraints are checked against the type's
        // fields as the database holds them, under `writes`, so a field
        // deleted meanwhile cannot leave a rule naming it.
        if patch.contains_key("rules") || patch.contains_key("title_constraints") {
            let row = ItemType::find_by_type(&self.inner.pool, machine_name)
                .await?
                .with_context(|| format!("content type '{machine_name}' not found"))?;
            let given = serde_json::json!({
                "rules": patch.get("rules"),
                "title_constraints": patch.get("title_constraints"),
            });
            refuse_invalid_rules(&self.definition_from_row(&row).fields, &given)?;
        }

        let title_label = patch
            .get("title_label")
            .and_then(|v| v.as_str())
            .and_then(normalize_label);

        // The merge reads the column as it stands when the row is written, so a
        // field added concurrently is not lost between a read here and a write.
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a type write")?;
        let opened = ItemType::open_for_write(&mut tx, machine_name)
            .await?
            .with_context(|| format!("content type '{machine_name}' not found"))?;
        let patch = serde_json::Value::Object(patch);
        if opened.row.kind == crate::content::kind::PROFILE_KIND {
            crate::content::profile_kind::refuse_moderation(&opened.row.settings, &patch)?;
        }
        let target = WriteTarget::of(&opened);
        let sql = format!(
            "UPDATE {table} SET \
                label = $2, \
                description = $3, \
                has_title = true, \
                title_label = COALESCE($4, {table}.title_label, 'Title'), \
                settings = {merge} || {kept} \
             WHERE {filter} \
             RETURNING {ITEM_TYPE_COLS}",
            table = target.table,
            merge = merge_settings_sql(target.table, "$5"),
            kept = ItemType::kept_settings_sql(target.table),
            filter = target.filter(5),
        );
        let mut query = sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(machine_name)
            .bind(label)
            .bind(description)
            .bind(title_label)
            .bind(patch);
        if let Some(site) = target.site {
            query = query.bind(site);
        }
        // The merged definition of a media type still names a known source
        // and its source field, or the write rolls back.
        let row = query
            .fetch_optional(&mut *tx)
            .await
            .context("failed to update item_type")?
            .with_context(|| format!("content type '{machine_name}' not found"))?;
        row.refuse_invalid_media()?;
        if opened.unchanged_by(&row) && !unique_check::changed(&mut tx).await? {
            // It says what the shipped type says: the site needs no copy.
            return tx.rollback().await.context("failed to undo a type write");
        }
        tx.commit()
            .await
            .context("failed to commit the type write")?;

        self.cache_written(&row, target.site, target.site.is_none());
        info!(type_name = %machine_name, "content type updated");
        Ok(())
    }

    /// Add a field to a content type.
    ///
    /// This is the single place the "no two fields with one machine name" rule
    /// lives. Both admin routes call it and map [`AddFieldError`] to a message;
    /// anything else that adds a field inherits the same refusal rather than
    /// repeating the check.
    pub async fn add_field(
        &self,
        type_name: &str,
        field_name: &str,
        field_label: &str,
        field_type: &str,
    ) -> Result<(), AddFieldError> {
        self.add_field_in_category(type_name, field_name, field_label, field_type, None)
            .await
    }

    /// [`Self::add_field`], with the category a `category_reference` field
    /// holds tags of. That kind needs one, and it must exist
    /// ([`AddFieldError::CategoryRequired`], [`AddFieldError::UnknownCategory`]);
    /// every other kind ignores it.
    pub async fn add_field_in_category(
        &self,
        type_name: &str,
        field_name: &str,
        field_label: &str,
        field_type: &str,
        category: Option<&str>,
    ) -> Result<(), AddFieldError> {
        let def = self
            .get_or_load(type_name)
            .await?
            .context("content type not found")?;

        let of_comments = self.kind_of(type_name) == crate::content::kind::COMMENT_KIND;
        if of_comments && let Some(problem) = comment_fields::name_problem(field_name) {
            return Err(AddFieldError::NameNotForComments { problem });
        }

        // Compared with `==`, which is how `update_field`, `delete_field` and
        // every other field lookup in the kernel compares a machine name.
        // `is_valid_machine_name` confines admin-supplied names to lowercase
        // ASCII before they get here, so there is no case to fold.
        let taken = || AddFieldError::DuplicateFieldName {
            field_name: field_name.to_string(),
        };
        if def.fields.iter().any(|f| f.field_name == field_name)
            || super::menu_link_kind::takes_name(type_name, field_name)
        {
            return Err(taken());
        }

        let field_type = parse_field_type(
            field_type,
            &self.inner.field_kinds.get().cloned().unwrap_or_default(),
        )
        .ok_or_else(|| AddFieldError::UnknownFieldType {
            field_type: field_type.to_string(),
        })?;
        let field_type = match field_type {
            FieldType::CategoryReference(_) => {
                let category = category
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .ok_or(AddFieldError::CategoryRequired)?;
                FieldType::CategoryReference(self.existing_category(category).await?)
            }
            other => other,
        };
        if of_comments && !comment_fields::supports(&field_type) {
            return Err(AddFieldError::TypeNotForComments {
                problem: comment_fields::UNSUPPORTED.to_string(),
            });
        }

        // A new long text field is edited in the rich text editor.
        let settings = if matches!(field_type, FieldType::TextLong) {
            serde_json::json!({ super::rich_text::SETTING: super::rich_text::RICH_TEXT })
        } else {
            serde_json::json!({})
        };
        let added = FieldDefinition {
            field_name: field_name.to_string(),
            field_type,
            label: field_label.to_string(),
            required: false,
            cardinality: 1,
            settings,
            personal_data: false,
        };

        // Through `change_fields`, which merges into the existing settings.
        // This used to build `{"fields": ...}` and write it over the whole
        // column, so adding a field dropped `title_label`, `published_default`
        // and every other settings key the type carried.
        self.change_fields(type_name, |_, def| {
            // Added by another server since.
            if def.fields.iter().any(|f| f.field_name == field_name) {
                return Err(taken());
            }
            def.fields.push(added);
            Ok(())
        })
        .await
        .map_err(|e| match e {
            AddFieldError::Other(e) => match comment_fields::used_for_links(&e) {
                Some(problem) => AddFieldError::NameNotForComments { problem },
                None => e.into(),
            },
            e => e,
        })?;

        info!(type_name = %type_name, field = %field_name, "field added");
        Ok(())
    }

    /// Change the fields of a content type: `change` is given the type as its row holds it
    /// once it is locked, and the field list it leaves is merged into the existing
    /// settings so that non-field keys (`title_label`, `published_default`,
    /// etc.) are preserved.
    ///
    /// The definition is read under the lock because another server, or the end of a check
    /// ([`unique_check`]), may write it at any time: a list read before and written whole
    /// would undo that.
    ///
    /// Through [`merge_settings_sql`], the same rule `update` writes by. A
    /// column that is not an object becomes the canonical object shape: it
    /// cannot carry a "fields" key, and leaving it alone is how a field edit
    /// used to report success while writing nothing.
    async fn change_fields<T, E: From<anyhow::Error>>(
        &self,
        type_name: &str,
        change: impl FnOnce(&ItemType, &mut ContentTypeDefinition) -> Result<T, E>,
    ) -> Result<T, E> {
        self.change_fields_and_checks(type_name, None, change).await
    }

    /// [`Self::change_fields`], which for `asked` also changes whether that field is to be
    /// unique: `false` stops a check of it. Somebody waits for the answer, so it gives up
    /// ([`unique_check::Busy`]) when items of the type are being saved for long.
    async fn change_fields_and_checks<T, E: From<anyhow::Error>>(
        &self,
        type_name: &str,
        asked: Option<(&str, bool)>,
        change: impl FnOnce(&ItemType, &mut ContentTypeDefinition) -> Result<T, E>,
    ) -> Result<T, E> {
        // Held from the read to the cache update; see `writes`.
        let _write = self.inner.writes.lock().await;
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a type write")?;
        if asked.is_some() {
            unique_check::wait_shortly(&mut tx).await?;
        }
        let opened = ItemType::open_for_write(&mut tx, type_name)
            .await
            .map_err(unique_check::told_busy)?
            .with_context(|| format!("content type '{type_name}' not found"))?;
        let mut def = self.definition_from_row(&opened.row);
        let changed = change(&opened.row, &mut def)?;
        if let Some((field, false)) = asked {
            unique_check::stop_with_write(&mut tx, field).await?;
        }
        self.persist_fields(tx, opened, &def)
            .await
            .map_err(unique_check::told_busy)?;
        Ok(changed)
    }

    /// Write the fields of `def` to the row `opened` holds, and commit `tx`. The caller
    /// holds `writes`.
    async fn persist_fields(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        opened: OpenedItemType,
        def: &ContentTypeDefinition,
    ) -> Result<()> {
        let type_name = def.machine_name.as_str();
        // What a field is because of its kind is read each time, and no choice
        // of the site's: stored, it would be one, in the next export too.
        let mut fields = def.fields.clone();
        fields
            .iter_mut()
            .for_each(crate::content::translation::forget_shared_by_kind);
        let patch = serde_json::json!({
            "fields": serde_json::to_value(&fields).context("serialize fields")?,
        });

        if opened.row.kind == crate::content::kind::PROFILE_KIND {
            use crate::content::profile_kind;
            // A field being checked is held to what a unique one is.
            let of = opened.site;
            let stored =
                &unique_check::with_asked(&mut tx, of, type_name, &opened.row.settings).await?;
            let patch = unique_check::with_asked(&mut tx, of, type_name, &patch).await?;
            let refused = |e: anyhow::Error| CreateContentTypeError::InvalidRules {
                problem: format!("{e}."),
            };
            profile_kind::refuse_changing_own_fields(stored, &patch).map_err(refused)?;
            if let Err(e) =
                profile_kind::refuse_links_left(&mut tx, opened.site, stored, &patch).await
            {
                return Err(match e.is::<profile_kind::LinksLeft>() {
                    true => refused(e).into(),
                    false => e,
                });
            }
        }
        let target = WriteTarget::of(&opened);
        let patch_sql = format!(
            "jsonb_build_object('fields', {})",
            keep_records_sql(target.table, "$2")
        );
        let sql = format!(
            "UPDATE {table} SET settings = {merge} WHERE {filter} RETURNING {ITEM_TYPE_COLS}",
            table = target.table,
            merge = merge_settings_sql(target.table, &patch_sql),
            filter = target.filter(2),
        );
        let mut query = sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .bind(&patch);
        if let Some(site) = target.site {
            query = query.bind(site);
        }
        // A media type keeps a source field of its source's kind, or the
        // write rolls back.
        let row = query
            .fetch_optional(&mut *tx)
            .await
            .context("failed to update item_type")?
            .with_context(|| format!("content type '{type_name}' not found"))?;
        row.refuse_invalid_media()?;
        if opened.unchanged_by(&row) && !unique_check::changed(&mut tx).await? {
            // It says what the shipped type says: the site needs no copy.
            return tx.rollback().await.context("failed to undo a type write");
        }
        // A comment is found by the words of the fields its type has, and no longer by
        // those of one that goes or is limited.
        let site = crate::tenant_scope::write_tenant();
        let reread = crate::search::entries::fields_changed(&mut tx, site, &row.type_name).await?;
        tx.commit()
            .await
            .context("failed to commit the type write")?;
        if reread {
            crate::search::reindexed(site);
        }

        self.cache_written(&row, target.site, target.site.is_none());
        Ok(())
    }

    /// Store `unique` on the field of `check`, whose every value is claimed once, and
    /// remove the check, in one transaction. Writes of the type's items wait for it, and
    /// it for them no longer than `patience` milliseconds. A profile's field that not
    /// everybody sees any more stays as it is, and the check is stopped.
    ///
    /// # Errors
    ///
    /// When a lock was not free in time, which changes nothing, or a statement fails.
    pub(crate) async fn finish_unique(
        &self,
        check: &unique_check::UniqueCheck,
        patience: u64,
    ) -> Result<()> {
        // Held from the read to the cache update; see `writes`.
        let _write = self.inner.writes.lock().await;
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a type write")?;
        sqlx::query(AssertSqlSafe(format!(
            "SET LOCAL lock_timeout = '{patience}ms'"
        )))
        .execute(&mut *tx)
        .await
        .context("failed to bound the wait for a lock")?;
        ItemType::wait_for_site_deletions(&mut tx).await?;
        let Some(stored) =
            ItemType::lock_settings(&mut tx, check.tenant_id, &check.item_type).await?
        else {
            return Ok(());
        };
        let asked =
            unique_check::with_asked(&mut tx, check.tenant_id, &check.item_type, &stored).await?;
        let of_profiles = check.item_type == crate::content::kind::PROFILE_TYPE;
        let field = |settings: &serde_json::Value| {
            settings
                .get("fields")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .find(|f| f["field_name"] == check.field.as_str())
                .map(|f| f["settings"].clone())
        };
        if of_profiles
            && let Some(next) = field(&asked)
            && crate::content::profile_kind::makes_closed_unique(None, &next)
        {
            unique_check::stop(&mut tx, check.id, &check.item_type).await?;
            return tx.commit().await.context("failed to stop the check");
        }
        let row = ItemType::store_unique(&mut tx, check).await?;
        tx.commit()
            .await
            .context("failed to commit the type write")?;
        if let Some((row, template)) = row {
            self.cache_written(&row, check.tenant_id, template);
            info!(type_name = %check.item_type, field = %check.field, "the field is unique now");
        }
        Ok(())
    }

    /// Update properties of an existing field (label, required, cardinality).
    pub async fn update_field(
        &self,
        type_name: &str,
        field_name: &str,
        label: &str,
        required: bool,
        cardinality: i32,
    ) -> Result<()> {
        self.change_fields(type_name, |_, def| {
            let field = field_of(def, field_name)?;
            field.label = label.to_string();
            field.required = required;
            field.cardinality = cardinality;
            anyhow::Ok(())
        })
        .await?;
        info!(type_name = %type_name, field = %field_name, "field updated");
        Ok(())
    }

    /// Set one key of a field's `settings` (B207: `filterable`), keeping the
    /// rest.
    pub async fn set_field_setting(
        &self,
        type_name: &str,
        field_name: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<()> {
        self.change_fields(type_name, |_, def| {
            let field = field_of(def, field_name)?;
            if !field.settings.is_object() {
                field.settings = serde_json::Value::Object(serde_json::Map::new());
            }
            if let Some(settings) = field.settings.as_object_mut() {
                settings.insert(key.to_string(), value);
            }
            anyhow::Ok(())
        })
        .await?;
        info!(type_name = %type_name, field = %field_name, key, "field setting updated");
        Ok(())
    }

    /// Store the limits of several fields of a type in one write (B531):
    /// `settings.access` of each named field, removed when it is open. The
    /// type's other settings and fields are kept.
    pub async fn set_field_limits(
        &self,
        type_name: &str,
        limits: &[(String, crate::content::field_limits::FieldLimits)],
    ) -> Result<()> {
        self.change_fields(type_name, |_, def| {
            for (name, wanted) in limits {
                wanted.store(&mut field_of(def, name)?.settings);
            }
            anyhow::Ok(())
        })
        .await?;
        info!(type_name = %type_name, "field limits updated");
        Ok(())
    }

    /// Apply the admin field form's whole edit to one field in one write:
    /// its label, required flag and cardinality, and, when given, its
    /// category (a `CategoryReference` field, which must exist), its allowed
    /// values (a `List` field, replacing what it held) and its other
    /// `settings` keys.
    ///
    /// The type is read and written while its row is locked, so a refused edit
    /// changes nothing and two edits never write over each
    /// other from the same stale read. Values already stored are not
    /// rewritten: the next write of the field is checked against its new
    /// definition, and the item page shows the escaped key for a List value
    /// no longer on the list.
    ///
    /// Returns whether a `List` field's labels changed for a key it already
    /// had or lost a key, the change that leaves stored search text stale:
    /// the caller reindexes the type ([`crate::search::SearchService::reindex_own_type`]).
    /// Never of a comment type, whose entries the edit's own transaction made again.
    pub async fn edit_field(
        &self,
        type_name: &str,
        field_name: &str,
        edit: FieldEdit<'_>,
    ) -> Result<bool, AddFieldError> {
        let category = match edit.category {
            Some(category) => Some(self.existing_category(category.trim()).await?),
            None => None,
        };

        let asked = edit.unique.map(|unique| (field_name, unique));
        let labels_changed = self
            .change_fields_and_checks(
                type_name,
                asked,
                |row, def| -> Result<bool, AddFieldError> {
                    let field = field_of(def, field_name)?;
                    let held = field.settings.pointer("/constraints/unique").cloned();

                    field.label = edit.label.to_string();
                    field.required = edit.required;
                    field.cardinality = edit.cardinality;
                    if let Some(category) = category {
                        let FieldType::CategoryReference(current) = &mut field.field_type else {
                            return Err(anyhow::anyhow!(
                                "field '{field_name}' is not a category reference"
                            )
                            .into());
                        };
                        *current = category;
                    }
                    if !field.settings.is_object() {
                        field.settings = serde_json::Value::Object(serde_json::Map::new());
                    }
                    let mut labels_changed = false;
                    if let Some(values) = edit.allowed_values {
                        if !matches!(field.field_type, FieldType::List) {
                            return Err(
                                anyhow::anyhow!("field '{field_name}' is not a list").into()
                            );
                        }
                        let before = crate::content::field_value::list_options(&field.settings);
                        labels_changed = before.iter().any(|(key, label)| {
                            !values.iter().any(|(k, l)| k == key && l == label)
                        });
                        let array: Vec<serde_json::Value> = values
                            .iter()
                            .map(|(key, label)| serde_json::json!({ "key": key, "label": label }))
                            .collect();
                        if let Some(settings) = field.settings.as_object_mut() {
                            settings
                                .insert("allowed_values".into(), serde_json::Value::Array(array));
                        }
                    }
                    if let Some(settings) = field.settings.as_object_mut() {
                        for (key, value) in edit.settings {
                            settings.insert((*key).to_string(), value.clone());
                        }
                    }
                    let unique = match edit.unique {
                        Some(true) => None,
                        Some(false) => Some(None),
                        None => Some(held),
                    };
                    match unique {
                        Some(Some(held)) => unique_check::ask(&mut field.settings, &held),
                        Some(None) => {
                            let constraints = field.settings.get_mut("constraints");
                            if let Some(own) =
                                constraints.and_then(serde_json::Value::as_object_mut)
                            {
                                own.remove("unique");
                            }
                        }
                        None => {}
                    }
                    if let Some(problem) =
                        crate::content::field_values::field_definition_problem(field)
                    {
                        return Err(anyhow::anyhow!("field '{field_name}': {problem}").into());
                    }
                    // A `visible_when` on a field a `required_when` rule requires would
                    // let the form hide a field it then demands.
                    if let Some(problem) = rules::type_problem(&def.fields, &row.settings) {
                        return Err(anyhow::anyhow!("field '{field_name}': {problem}").into());
                    }
                    Ok(labels_changed && row.kind != crate::content::kind::COMMENT_KIND)
                },
            )
            .await?;
        info!(type_name = %type_name, field = %field_name, "field updated");
        Ok(labels_changed)
    }

    /// `category` if this request's site has a category of that machine name.
    async fn existing_category(&self, category: &str) -> Result<String, AddFieldError> {
        if category.is_empty() {
            return Err(AddFieldError::CategoryRequired);
        }
        if crate::models::Category::exists(&self.inner.pool, category)
            .await
            .context("failed to look the category up")?
        {
            Ok(category.to_string())
        } else {
            Err(AddFieldError::UnknownCategory {
                category: category.to_string(),
            })
        }
    }

    /// Remove a field from a content type.
    ///
    /// Refused with [`CreateContentTypeError::InvalidRules`] when the type's
    /// rules across fields would then name a field it no longer has: the
    /// rule is changed or removed first.
    pub async fn delete_field(&self, type_name: &str, field_name: &str) -> Result<()> {
        self.change_fields(type_name, |row, def| {
            if row.kind == crate::content::kind::COMMENT_KIND
                && comment_fields::OWN.contains(&field_name)
            {
                anyhow::bail!("field '{field_name}' is part of every comment");
            }

            let before = def.fields.len();
            let problems_before = rules::type_problems(&def.fields, &row.settings);
            def.fields.retain(|f| f.field_name != field_name);
            if def.fields.len() == before {
                anyhow::bail!("field '{field_name}' not found on type '{type_name}'");
            }
            let introduced: Vec<String> = rules::type_problems(&def.fields, &row.settings)
                .into_iter()
                .filter(|p| !problems_before.contains(p))
                .collect();
            if !introduced.is_empty() {
                return Err(CreateContentTypeError::InvalidRules {
                    problem: format!("rules: {}.", introduced.join("; ")),
                }
                .into());
            }
            anyhow::Ok(())
        })
        .await?;
        info!(type_name = %type_name, field = %field_name, "field deleted");
        Ok(())
    }

    /// List content type names.
    pub fn type_names(&self) -> Vec<String> {
        self.list().into_iter().map(|d| d.machine_name).collect()
    }

    /// Check if a content type exists.
    pub fn exists(&self, type_name: &str) -> bool {
        self.get(type_name).is_some()
    }

    /// Get the number of registered content types.
    pub fn len(&self) -> usize {
        (self.inner.types.entry_count() + self.inner.site_types.entry_count()) as usize
    }

    /// Check if registry is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forget the type `type_name` as the request's site reads it: its own and the
    /// shared one.
    pub fn invalidate(&self, type_name: &str) {
        self.forget(None, type_name);
        self.forget(Some(crate::tenant_scope::write_tenant()), type_name);
    }

    /// Clear all cached content types. `get` answers `None` until the next
    /// [`Self::reload_from_db`], which is what a bump from another server runs.
    pub fn clear(&self) {
        self.inner.types.invalidate_all();
        self.inner.site_types.invalidate_all();
        self.inner.facts.write().clear();
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    #[test]
    fn content_type_registry_placeholder() {
        // Full tests require database connection.
        // See tests/item_test.rs for ContentTypeDefinition tests.
    }

    /// The add field form's `plugin:<kind>` is accepted for a kind a loaded
    /// plugin declared, and refused for any other.
    #[test]
    fn plugin_kinds_parse_only_when_declared() {
        use super::parse_field_type;
        use crate::content::field_kinds::FieldKinds;
        use trovato_sdk::types::{FieldKind, FieldKindPart, FieldType, PartInput};

        let kind = FieldKind::new("geo:point", "Point").part(FieldKindPart::new(
            "lat",
            "Latitude",
            PartInput::number(),
        ));
        let (kinds, problems) = FieldKinds::build(vec![("geo".to_string(), vec![kind])]);
        assert!(problems.is_empty());

        assert!(matches!(
            parse_field_type("plugin:geo:point", &kinds),
            Some(FieldType::Plugin { kind }) if kind == "geo:point"
        ));
        assert!(parse_field_type("plugin:geo:other", &kinds).is_none());
        assert!(parse_field_type("plugin:geo:point", &FieldKinds::default()).is_none());
        assert!(parse_field_type("plugin:", &kinds).is_none());
        assert!(matches!(
            parse_field_type("text", &FieldKinds::default()),
            Some(FieldType::Text { .. })
        ));
    }
}
