//! Configuration storage abstraction layer.
//!
//! This module provides a unified interface for accessing all config entities,
//! and the YAML export and import built on it ([`yaml`]).
//!
//! # Entity Types
//!
//! - `item_type` - Content type definitions (includes field definitions in settings)
//! - `search_field_config` - Search index configuration per content type/field
//! - `category` - Category definitions
//! - `tag` - Tag (term) definitions within categories
//! - `variable` - Site configuration variables
//! - `gather_query` - Gather query definitions (filters, sorts, display)
//! - `url_alias` - URL path aliases
//! - `role` - Role definitions
//! - `stage` - Stage definitions (editorial workflow stages)
//! - `tile` - Tile definitions (UI region components)
//! - `text_format` - Text formats and the tags they allow
//! - `menu` - Menus, by machine name; the links in them are `menu_link`
//! - `menu_link` - Menu link definitions
//! - `lens` - Lens configurations, `lens.<item_type>.<lens>`
//! - `file` - Managed files, with their bytes
//! - `plugin_status` - Which plugins are enabled
//! - every table a plugin manifest names under `[config] tables`, one entity
//!   per row (see [`plugin_config`])
//!
//! # Usage
//!
//! ```ignore
//! // Load a config entity
//! let item_type = storage.load("item_type", "blog").await?;
//!
//! // List all entities of a type
//! let categories = storage.list("category", None).await?;
//! ```

mod direct;
pub mod plugin_config;
pub mod preview;
pub mod site;
pub mod yaml;

use std::fmt;

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use direct::DirectConfigStorage;
pub use plugin_config::{ConfigPluginStatus, PluginConfigSet, PluginRow};

/// `site_config` keys that record what the running site has done or found,
/// not how it is configured. Variable export skips them and import ignores
/// them, so a config set never carries one site's state into another.
///
/// - `installed`: whether the installer has run on this database.
/// - `update_status`: the last release check's answer.
/// - `update_check`: whether this deployment checks for releases.
/// - `queue_runner`: whether this deployment runs the resident queue runner.
/// - `main_menu_seeded`: whether the main site was given its first menu.
/// - `file_store`: the store this site's servers keep files in.
/// - `privacy_notice_changed`: when the privacy notice's label last changed here.
pub const RUNTIME_STATE_KEYS: &[&str] = &[
    "installed",
    crate::update_status::UPDATE_STATUS_KEY,
    crate::update_status::UPDATE_CHECK_KEY,
    "queue_runner",
    crate::services::site_menu::MAIN_SITE_KEY,
    crate::file::FILE_STORE_KEY,
    crate::models::site_config::PRIVACY_NOTICE_CHANGED_KEY,
];

/// `site_config` keys that hold a secret and that no plugin manifest declares. Export writes
/// the reference `env:TROVATO_SECRET_VARIABLE_<KEY>_VALUE` in place of the value (nothing
/// when the value is empty), and import resolves it as it does a plugin
/// table's secret column (see [`plugin_config`]).
///
/// - `plugin.trovato_mail_postmark.server_token`: the Postmark server token
///   `trovato_mail_postmark` sends with each message (B315).
/// - `plugin.trovato_message_twilio.auth_token`: the Twilio auth token
///   `trovato_message_twilio` sends with each message (B318).
/// - `smtp_password`: no longer written or read (B26 moved SMTP to the
///   environment and deleted the key), but a database restored from an older
///   export may hold it again, and export must never write it.
///
/// A plugin's own `plugin.{plugin}.{setting}` secret is not listed here: it is
/// a `[config.settings.<setting>]` entry of type `secret` in that plugin's
/// manifest (B358), checked by [`is_secret_variable_key`] instead. Declaring
/// it there, once, is what lets `/admin/plugins/{plugin}/settings` and export
/// agree about which keys are secret with no second list to keep in sync.
/// `trovato_mail_postmark` predates that mechanism and has not been converted
/// to it; the entry above stands in for it until it is.
pub const SECRET_VARIABLE_KEYS: &[&str] = &[
    "plugin.trovato_mail_postmark.server_token",
    "plugin.trovato_message_twilio.auth_token",
    "smtp_password",
];

/// Whether `key` holds a secret: a [`SECRET_VARIABLE_KEYS`] entry, or a
/// `plugin.{plugin}.{setting}` key a loaded plugin manifest declares
/// `secret` under `[config.settings]`.
///
/// `storage.plugins()` is `None` for a [`ConfigStorage`] built with no
/// manifests at hand, and a `plugin.*` key's own plugin can be missing from a
/// `Some` set too (its manifest failed to load, or it is not on disk where
/// this storage looks). Either way the declaration cannot be read, so the
/// setting's own name is judged the way `redact_for_export` already judges an
/// undeclared plugin table column
/// ([`plugin_config::looks_like_credential`]): a name that says `secret`,
/// `password` or similar is treated as one regardless. A manifest that is at
/// hand and simply does not declare the setting a `secret` is trusted: the
/// heuristic only covers what a declaration cannot be read for, not what it
/// positively says is not one.
pub fn is_secret_variable_key(storage: &dyn ConfigStorage, key: &str) -> bool {
    if SECRET_VARIABLE_KEYS.contains(&key) {
        return true;
    }
    let Some(rest) = key.strip_prefix("plugin.") else {
        return false;
    };
    let Some((plugin, setting)) = rest.split_once('.') else {
        return false;
    };
    match storage.plugins().and_then(|plugins| plugins.info(plugin)) {
        // The manifest is at hand: what it says is final, declared or not.
        Some(info) => info.config.settings.setting(setting).is_some_and(|decl| {
            matches!(decl.kind, crate::settings_schema::FieldKind::Secret { .. })
        }),
        // No manifest to read: fall back on the name.
        None => plugin_config::looks_like_credential(setting),
    }
}

/// The column a variable's secret is in, for [`plugin_config::secret_env_name`].
pub const SECRET_VARIABLE_COLUMN: &str = "value";

use crate::gather::types::GatherQuery;
use crate::models::tile::Tile;
use crate::models::{Category, ItemType, Language, Menu, MenuLink, Role, Stage, Tag, UrlAlias};

/// A content item as represented in config YAML for import/export.
///
/// Lighter than the full `Item` model — includes only the fields
/// that a site builder would define in a YAML file. Database-managed
/// fields are filled on import: `item_group_id` is the item's own id, and
/// `search_vector` is computed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigItem {
    /// Item UUID. If provided, used as-is; if absent, generated on import.
    #[serde(default = "generate_uuid")]
    pub id: Uuid,

    /// Content type machine name (e.g., "conference").
    #[serde(rename = "type")]
    pub item_type: String,

    /// Item title.
    pub title: String,

    /// Language code (default: "en").
    #[serde(default = "default_language")]
    pub language: String,

    /// Publication status (0=unpublished, 1=published; default: 1).
    #[serde(default = "default_status")]
    pub status: i16,

    /// Dynamic fields as key-value pairs.
    #[serde(default)]
    pub fields: serde_json::Value,

    /// Promote to the front page (default: false).
    #[serde(default)]
    pub promote: bool,

    /// Sticky at the top of lists (default: false).
    #[serde(default)]
    pub sticky: bool,

    /// Unix timestamp when created (default: current time).
    #[serde(default)]
    pub created: i64,

    /// Unix timestamp when changed (default: current time).
    #[serde(default)]
    pub changed: i64,

    /// The item's own comment setting, `open`, `closed` or `hidden`. Absent
    /// follows its type on insert and keeps what the item has on re-import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_mode: Option<String>,
}

/// Whether `stored` holds the words of the file `translation`, so that writing
/// it would change nothing. Such a file is never refused: older code stored
/// translations that are refused today, and a site's own export holds them.
pub(crate) fn same_words(
    stored: Option<&ConfigEntity>,
    translation: &ConfigItemTranslation,
) -> bool {
    matches!(stored, Some(ConfigEntity::ItemTranslation(s))
        if s.title == translation.title && s.fields == translation.fields
            && s.status == translation.status)
}

/// Why a file's translation is refused, naming what it names: the text for
/// [`crate::content::TranslationRefused`] of a config file.
pub(crate) fn translation_refusal(
    translation: &ConfigItemTranslation,
    refused: crate::content::TranslationRefused,
) -> String {
    use crate::content::TranslationRefused as Refused;
    let ConfigItemTranslation {
        item_id, language, ..
    } = translation;
    match refused {
        Refused::NoItem => format!("item_translation names item {item_id}, which does not exist"),
        Refused::Language => {
            format!("item_translation names language '{language}', which the site does not have")
        }
        Refused::OwnLanguage => format!(
            "item_translation translates item {item_id} into '{language}', the item's own language"
        ),
        Refused::Comment
        | Refused::Kind
        | Refused::OfNoItem
        | Refused::Denied
        | Refused::Title
        | Refused::LongTitle
        | Refused::Fields
        | Refused::UnstorableTitle
        | Refused::UnstorableFields => {
            format!("item_translation of item {item_id} into '{language}': {refused}")
        }
    }
}

/// One language's translation of a content item, as a config file.
///
/// Stored at `item_translation.<item uuid>.<language>.yml`.
/// The config filename parser splits an entity file on its *first* dot, so the
/// id is the whole `<uuid>.<language>` string and no parser change was needed to
/// carry two keys in one name.
///
/// The item it translates must already exist. Config import applies entity types
/// in dependency order and this one comes after `item`, `tile` and `menu_link`, so a set
/// that ships an item and its translations together imports in one pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigItemTranslation {
    /// The item being translated.
    pub item_id: Uuid,

    /// The language this translation is in. Must be a language the site knows,
    /// and must not be the item's own language.
    pub language: String,

    /// The translated title.
    pub title: String,

    /// The translated field values, by field name. A link is whole here, as in an
    /// item's file, though only its title is the translation's.
    #[serde(default)]
    pub fields: serde_json::Value,

    /// 1 when readers get the words, 0 for a translation that was removed from
    /// the site. A file without it is of a published one.
    #[serde(default = "published")]
    pub status: i16,
}

fn published() -> i16 {
    1
}

/// A managed file shipped by a config set: `file.<uuid>.yml`.
///
/// The YAML holds the metadata and `path`, the location of the bytes relative
/// to the config set's directory (by convention `files/<filename>`). The bytes
/// stay in their own file, never base64 in YAML. Import reads them during
/// validation, through the same checks an upload gets, and stores the file
/// `Permanent` under this id; see [`crate::file::FileService::store`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigFile {
    /// The `file_managed` id an item's File field names.
    pub id: Uuid,

    /// The file's name, as shown to users. Its extension must map to `filemime`.
    pub filename: String,

    /// The file's type. Must be in the upload allowlist and agree with the
    /// bytes' magic numbers.
    pub filemime: String,

    /// Alternative text for an image. Absent means nobody has said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_text: Option<String>,

    /// The bytes' path relative to the config set directory. Empty means
    /// `files/<filename>`. It must stay inside the directory: no absolute path,
    /// no `..`, no symlink leading out.
    #[serde(default)]
    pub path: String,

    /// Where the file store keeps the bytes, `file_managed.uri`, as exported
    /// (hosted tenancy S16). An import keeps it, under the importing site's
    /// own prefix, for a file it creates; absent means a new storage URI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,

    /// The address the file is served at when that is not its storage key,
    /// `file_managed.public_path` (S16). An import keeps it for a file it
    /// creates, while no other of the site's files answers there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_path: Option<String>,

    /// The bytes, read at import or loaded for export. Never serialized.
    #[serde(skip)]
    pub data: Option<Vec<u8>>,
}

impl ConfigFile {
    /// `path`, or the `files/<filename>` convention when it is empty.
    pub fn bytes_path(&self) -> String {
        if self.path.trim().is_empty() {
            format!("files/{}", self.filename)
        } else {
            self.path.clone()
        }
    }
}

fn generate_uuid() -> Uuid {
    Uuid::now_v7()
}

fn default_language() -> String {
    "en".to_string()
}

fn default_status() -> i16 {
    1
}

/// A lens configuration as a config set holds it: the config entity
/// `lens.<item_type>.<lens>`, its id the type and the lens joined by a dot.
/// Imported after item types, and checked against the type's fields when it
/// is saved (`display::lens::validate`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigLens {
    /// The item type.
    pub item_type: String,
    /// The lens.
    pub lens: String,
    /// The layout.
    #[serde(default)]
    pub layout: crate::display::lens::Layout,
    /// The fields drawn, in order.
    #[serde(default)]
    pub fields: Vec<crate::display::lens::LensField>,
    /// The groups fields may be drawn in.
    #[serde(default)]
    pub groups: Vec<crate::display::lens::LensGroup>,
}

impl ConfigLens {
    /// The configuration it holds.
    pub fn config(&self) -> crate::display::lens::LensConfig {
        crate::display::lens::LensConfig {
            layout: self.layout.clone(),
            fields: self.fields.clone(),
            groups: self.groups.clone(),
        }
    }

    /// Why it is refused when the site has no such item type.
    fn unknown_type(&self) -> String {
        format!(
            "lens.{}.{} names item type '{}', which does not exist",
            self.item_type, self.lens, self.item_type
        )
    }

    /// Why it is refused, every problem of `errors` named.
    fn refusal(&self, errors: &[crate::display::lens::LensError]) -> String {
        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
        format!(
            "invalid lens.{}.{}: {}",
            self.item_type,
            self.lens,
            errors.join("; ")
        )
    }

    /// A stored configuration as a config set holds it.
    pub fn from_stored(stored: crate::display::store::StoredLens) -> Self {
        Self {
            item_type: stored.item_type,
            lens: stored.lens,
            layout: stored.config.layout,
            fields: stored.config.fields,
            groups: stored.config.groups,
        }
    }
}

/// The definitions of the fields `item_type` has.
fn field_definitions(item_type: &ItemType) -> Result<Vec<trovato_sdk::types::FieldDefinition>> {
    let fields = item_type.settings.get("fields").cloned();
    Ok(fields
        .map(serde_json::from_value)
        .transpose()
        .context("the item type's field definitions do not parse")?
        .unwrap_or_default())
}

/// A configuration entity that can be stored and retrieved.
///
/// One variant per config entity type, each wrapping its model type.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "entity_type", content = "data")]
pub enum ConfigEntity {
    /// Content type definition (includes field definitions in settings).
    #[serde(rename = "item_type")]
    ItemType(ItemType),

    /// Search field configuration (which fields are indexed for search).
    #[serde(rename = "search_field_config")]
    SearchFieldConfig(SearchFieldConfig),

    /// Category definition.
    #[serde(rename = "category")]
    Category(Category),

    /// Tag (term) within a category.
    #[serde(rename = "tag")]
    Tag(Tag),

    /// Site configuration variable.
    #[serde(rename = "variable")]
    Variable {
        key: String,
        value: serde_json::Value,
    },

    /// Language definition.
    #[serde(rename = "language")]
    Language(Language),

    /// Gather query definition (filters, sorts, display).
    #[serde(rename = "gather_query")]
    GatherQuery(Box<GatherQuery>),

    /// URL alias (path rewriting).
    #[serde(rename = "url_alias")]
    UrlAlias(UrlAlias),

    /// Content item (conference, speaker, page, etc.).
    #[serde(rename = "item")]
    Item(ConfigItem),

    /// One language's translation of a content item.
    #[serde(rename = "item_translation")]
    ItemTranslation(ConfigItemTranslation),

    /// Role definition.
    #[serde(rename = "role")]
    Role(Role),

    /// Stage definition (editorial workflow stage).
    #[serde(rename = "stage")]
    Stage(Stage),

    /// Tile definition (UI region component).
    #[serde(rename = "tile")]
    Tile(Tile),

    /// Menu link definition.
    #[serde(rename = "menu")]
    Menu(Menu),
    #[serde(rename = "menu_link")]
    MenuLink(MenuLink),

    /// A text format (`content::text_format`).
    #[serde(rename = "text_format")]
    TextFormat(crate::content::text_format::TextFormat),

    /// A managed file and its bytes.
    #[serde(rename = "file")]
    File(ConfigFile),

    /// A lens configuration, `lens.<item_type>.<lens>` (`display::store`).
    #[serde(rename = "lens")]
    Lens(ConfigLens),

    /// A vote kind, `vote_kind.<name>` (`votes::kinds`).
    #[serde(rename = "vote_kind")]
    VoteKind(crate::votes::VoteKind),

    /// Whether a plugin is enabled.
    #[serde(rename = "plugin_status")]
    PluginStatus(ConfigPluginStatus),

    /// One row of a plugin config table. Its entity type is the table.
    #[serde(rename = "plugin_row")]
    PluginRow(PluginRow),
}

impl ConfigEntity {
    /// Get the entity type name.
    pub fn entity_type(&self) -> &str {
        match self {
            Self::ItemType(_) => "item_type",
            Self::SearchFieldConfig(_) => "search_field_config",
            Self::Category(_) => "category",
            Self::Tag(_) => "tag",
            Self::Variable { .. } => "variable",
            Self::Language(_) => "language",
            Self::GatherQuery(..) => "gather_query",
            Self::UrlAlias(_) => "url_alias",
            Self::Item(_) => "item",
            Self::ItemTranslation(_) => "item_translation",
            Self::Role(_) => "role",
            Self::Stage(_) => "stage",
            Self::Tile(_) => "tile",
            Self::Menu(_) => "menu",
            Self::MenuLink(_) => "menu_link",
            Self::TextFormat(_) => "text_format",
            Self::File(_) => "file",
            Self::Lens(_) => "lens",
            Self::VoteKind(_) => "vote_kind",
            Self::PluginStatus(_) => "plugin_status",
            Self::PluginRow(r) => &r.table,
        }
    }

    /// Get the entity ID as a string.
    pub fn id(&self) -> String {
        match self {
            Self::ItemType(t) => t.type_name.clone(),
            Self::SearchFieldConfig(f) => f.id.to_string(),
            Self::Category(c) => c.id.clone(),
            Self::Tag(t) => t.id.to_string(),
            Self::Variable { key, .. } => key.clone(),
            Self::Language(l) => l.id.clone(),
            Self::GatherQuery(q) => q.query_id.clone(),
            Self::UrlAlias(a) => a.id.to_string(),
            Self::Item(i) => i.id.to_string(),
            // `<uuid>.<language>`, which the filename parser reads back whole
            // because it splits an entity filename on its first dot only.
            Self::ItemTranslation(t) => format!("{}.{}", t.item_id, t.language),
            Self::Role(r) => r.id.to_string(),
            Self::Stage(s) => s.id.to_string(),
            Self::Tile(t) => t.id.to_string(),
            Self::Menu(m) => m.name.clone(),
            Self::MenuLink(m) => m.id.to_string(),
            Self::TextFormat(f) => f.format.clone(),
            Self::File(f) => f.id.to_string(),
            Self::Lens(l) => format!("{}.{}", l.item_type, l.lens),
            Self::VoteKind(k) => k.name.clone(),
            Self::PluginStatus(p) => p.name.clone(),
            Self::PluginRow(r) => r.id.clone(),
        }
    }

    /// Try to extract an ItemType from this entity.
    pub fn as_item_type(&self) -> Option<&ItemType> {
        match self {
            Self::ItemType(t) => Some(t),
            _ => None,
        }
    }

    /// Try to extract a SearchFieldConfig from this entity.
    pub fn as_search_field_config(&self) -> Option<&SearchFieldConfig> {
        match self {
            Self::SearchFieldConfig(f) => Some(f),
            _ => None,
        }
    }

    /// Try to extract a Category from this entity.
    pub fn as_category(&self) -> Option<&Category> {
        match self {
            Self::Category(c) => Some(c),
            _ => None,
        }
    }

    /// Try to extract a Tag from this entity.
    pub fn as_tag(&self) -> Option<&Tag> {
        match self {
            Self::Tag(t) => Some(t),
            _ => None,
        }
    }

    /// Try to extract a Variable from this entity.
    pub fn as_variable(&self) -> Option<(&str, &serde_json::Value)> {
        match self {
            Self::Variable { key, value } => Some((key, value)),
            _ => None,
        }
    }

    /// Consume and convert to ItemType if possible.
    pub fn into_item_type(self) -> Option<ItemType> {
        match self {
            Self::ItemType(t) => Some(t),
            _ => None,
        }
    }

    /// Consume and convert to Category if possible.
    pub fn into_category(self) -> Option<Category> {
        match self {
            Self::Category(c) => Some(c),
            _ => None,
        }
    }

    /// Consume and convert to Tag if possible.
    pub fn into_tag(self) -> Option<Tag> {
        match self {
            Self::Tag(t) => Some(t),
            _ => None,
        }
    }

    /// Consume and convert to SearchFieldConfig if possible.
    pub fn into_search_field_config(self) -> Option<SearchFieldConfig> {
        match self {
            Self::SearchFieldConfig(f) => Some(f),
            _ => None,
        }
    }

    /// Try to extract a Language from this entity.
    pub fn as_language(&self) -> Option<&Language> {
        match self {
            Self::Language(l) => Some(l),
            _ => None,
        }
    }

    /// Consume and convert to Language if possible.
    pub fn into_language(self) -> Option<Language> {
        match self {
            Self::Language(l) => Some(l),
            _ => None,
        }
    }

    /// Try to extract a GatherQuery from this entity.
    pub fn as_gather_query(&self) -> Option<&GatherQuery> {
        match self {
            Self::GatherQuery(q) => Some(q),
            _ => None,
        }
    }

    /// Consume and convert to GatherQuery if possible.
    pub fn into_gather_query(self) -> Option<GatherQuery> {
        match self {
            Self::GatherQuery(q) => Some(*q),
            _ => None,
        }
    }

    /// Try to extract a UrlAlias from this entity.
    pub fn as_url_alias(&self) -> Option<&UrlAlias> {
        match self {
            Self::UrlAlias(a) => Some(a),
            _ => None,
        }
    }

    /// Consume and convert to UrlAlias if possible.
    pub fn into_url_alias(self) -> Option<UrlAlias> {
        match self {
            Self::UrlAlias(a) => Some(a),
            _ => None,
        }
    }
}

impl fmt::Display for ConfigEntity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.entity_type(), self.id())
    }
}

/// Search field configuration.
///
/// Defines which fields are indexed for full-text search and their weights.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct SearchFieldConfig {
    /// Unique identifier.
    pub id: Uuid,

    /// Content type this config applies to.
    pub bundle: String,

    /// Field name to index (from JSONB fields).
    pub field_name: String,

    /// Search weight: A (highest) to D (lowest), or `none` for a shipped weight
    /// the site took away ([`crate::search::weights::REMOVED`]).
    pub weight: String,
}

/// Filter criteria for listing config entities.
///
/// This is intentionally simple for v1.0 - can be extended post-MVP.
#[derive(Debug, Clone, Default)]
pub struct ConfigFilter {
    /// Filter by a specific field value.
    pub field: Option<String>,

    /// Value to match for the field.
    pub value: Option<String>,

    /// Maximum number of results.
    pub limit: Option<usize>,

    /// Number of results to skip.
    pub offset: Option<usize>,
}

impl ConfigFilter {
    /// Create a new empty filter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Filter by a specific field.
    pub fn with_field(mut self, field: impl Into<String>, value: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self.value = Some(value.into());
        self
    }

    /// Limit results.
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Skip results.
    pub fn with_offset(mut self, offset: usize) -> Self {
        self.offset = Some(offset);
        self
    }
}

/// The core trait for config entity storage.
///
/// Config export and import go through this trait, one entity at a time.
#[async_trait]
pub trait ConfigStorage: Send + Sync {
    /// Load a single config entity by type and ID.
    ///
    /// Returns `None` if the entity doesn't exist.
    async fn load(&self, entity_type: &str, id: &str) -> Result<Option<ConfigEntity>>;

    /// Save a config entity (insert or update).
    ///
    /// The entity type and ID are extracted from the entity itself.
    async fn save(&self, entity: &ConfigEntity) -> Result<()>;

    /// Save the menu links of one import together, in the order given, and say
    /// of each whether it was saved. Only the tree they leave counts, not one
    /// they pass through on the way, so a storage with transactions saves them
    /// in one.
    ///
    /// # Errors
    ///
    /// When the links as a whole cannot be stored; none of them is then.
    async fn save_menu_links(&self, links: &[&crate::models::MenuLink]) -> Result<Vec<Result<()>>> {
        let mut saved = Vec::with_capacity(links.len());
        for link in links {
            saved.push(self.save(&ConfigEntity::MenuLink((*link).clone())).await);
        }
        Ok(saved)
    }

    /// Delete a config entity by type and ID.
    ///
    /// Returns `true` if an entity was deleted, `false` if it didn't exist.
    async fn delete(&self, entity_type: &str, id: &str) -> Result<bool>;

    /// List config entities of a given type, optionally filtered.
    async fn list(
        &self,
        entity_type: &str,
        filter: Option<&ConfigFilter>,
    ) -> Result<Vec<ConfigEntity>>;

    /// Check if a config entity exists.
    async fn exists(&self, entity_type: &str, id: &str) -> Result<bool> {
        Ok(self.load(entity_type, id).await?.is_some())
    }

    /// The plugins on disk, whose `[config] tables` extend the entity types
    /// this storage handles. `None` means kernel types and `plugin_status`
    /// only.
    fn plugins(&self) -> Option<&PluginConfigSet> {
        None
    }

    /// Load what the taps of `entity_type` need, before an import writes one: a
    /// tag or a stage (the category tag taps), or a translation
    /// (`tap_item_update`). A storage that loads the plugins only when an import
    /// needs them loads them here, and fails when it cannot, so nothing is
    /// written without the taps it should call. A no-op otherwise.
    async fn prepare_taps(&self, _entity_type: &str) -> Result<()> {
        Ok(())
    }

    /// The import that brought the `file` entities `files` has ended: forget
    /// what was kept of them for its items. A no-op by default.
    fn forget_files(&self, _files: &[Uuid]) {}

    /// An import is about to save the items `items`: a link of one of them may
    /// name another before that one is stored, and is looked up afterwards
    /// ([`Self::missing_links`]). A no-op by default, which checks every link
    /// against what is stored.
    fn expect_items(&self, _items: &[Uuid]) {}

    /// The links of the saved ones of `items` that name another of them which is
    /// not there now that all were tried, or cannot be linked to, each with the
    /// item it is in. None by default.
    async fn missing_links(
        &self,
        _items: &[Uuid],
    ) -> Result<Vec<(Uuid, crate::content::field_values::LinkTarget)>> {
        Ok(Vec::new())
    }

    /// What the saves since the last call did not store as its file said, for
    /// the import's report. None by default.
    fn take_warnings(&self) -> Vec<String> {
        Vec::new()
    }

    /// The import of the items `items` has ended: forget them. A no-op by
    /// default.
    fn forget_items(&self, _items: &[Uuid]) {}

    /// An import is about to check and save lenses, those of the names `coming`:
    /// load what the checks read, which only a server has loaded, and let one name
    /// another before that is stored. `enabled` is every plugin, and
    /// whether the import leaves it enabled. A no-op by default.
    async fn expect_lenses(
        &self,
        _coming: &std::collections::BTreeSet<String>,
        _enabled: &std::collections::BTreeMap<String, bool>,
    ) -> Result<()> {
        Ok(())
    }

    /// The import that brought the lenses `coming` has ended. A no-op by default.
    fn forget_lenses(&self, _coming: &std::collections::BTreeSet<String>) {}

    /// Whether the install this storage writes resolves sites by host
    /// (`host` mode), where each site's own gathers are served apart: what
    /// config import compares feed paths by. `false` (a single site, every
    /// gather compared with every other) unless the storage was told.
    fn host_mode(&self) -> bool {
        false
    }

    /// The largest file a `file` entity may carry: the process's upload
    /// ceiling (`UPLOAD_MAX_FILE_SIZE`). A config set has no uploader, so the
    /// limits an administrator sets per role and type do not apply to it.
    fn upload_ceiling(&self) -> u64 {
        crate::file::DEFAULT_UPLOAD_MAX_FILE_SIZE
    }

    /// The field kinds the loaded plugins declare, when this storage runs
    /// (or the command line import that loaded them). `None` cannot check the
    /// values of a plugin kind, so an import refuses them.
    fn field_kinds(&self) -> Option<&crate::content::field_kinds::FieldKinds> {
        None
    }
}

/// Entity type constants for use with ConfigStorage.
pub mod entity_types {
    /// Content type definitions.
    pub const ITEM_TYPE: &str = "item_type";

    /// Search field configuration per content type.
    pub const SEARCH_FIELD_CONFIG: &str = "search_field_config";

    /// Category definitions.
    pub const CATEGORY: &str = "category";

    /// Tag (term) definitions within categories.
    pub const TAG: &str = "tag";

    /// Site configuration variables.
    pub const VARIABLE: &str = "variable";

    /// Language definitions.
    pub const LANGUAGE: &str = "language";

    /// Gather query definitions.
    pub const GATHER_QUERY: &str = "gather_query";

    /// URL alias definitions.
    pub const URL_ALIAS: &str = "url_alias";

    /// Content items (conferences, speakers, pages, etc.).
    pub const ITEM: &str = "item";

    /// Role definitions.
    pub const ROLE: &str = "role";

    /// Stage definitions (editorial workflow stages).
    pub const STAGE: &str = "stage";

    /// Tile definitions (UI region components).
    pub const TILE: &str = "tile";

    /// Text formats (B108).
    pub const TEXT_FORMAT: &str = "text_format";

    /// Lens configurations, `lens.<item_type>.<lens>` (B478c).
    pub const LENS: &str = "lens";

    /// Vote kinds, `vote_kind.<name>` (B294a).
    pub const VOTE_KIND: &str = "vote_kind";

    /// Menu link definitions.
    pub const MENU: &str = "menu";
    pub const MENU_LINK: &str = "menu_link";

    /// One language's translation of a content item.
    ///
    /// A separate entity rather than a key on the item file, because a
    /// translation has its own identity: `(item_id, language)` is its primary
    /// key and it carries its own `created` and `changed`. The two things an
    /// item file does carry that the item struct does not (a tag's parents, a
    /// role's permissions) are both 1-to-N data with no identity of their own.
    pub const ITEM_TRANSLATION: &str = "item_translation";

    /// A managed file, with its bytes beside the YAML.
    pub const FILE: &str = "file";

    /// Whether each installed plugin is enabled.
    pub const PLUGIN_STATUS: &str = "plugin_status";
}

/// Helper to parse a tag ID from a string (UUID format).
pub fn parse_tag_id(id: &str) -> Result<Uuid> {
    id.parse::<Uuid>()
        .map_err(|e| anyhow::anyhow!("invalid tag ID '{id}': {e}"))
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn config_entity_type_names() {
        let item_type = ConfigEntity::ItemType(ItemType {
            kind: "content".to_string(),
            type_name: "blog".to_string(),
            label: "Blog".to_string(),
            description: None,
            has_title: true,
            title_label: None,
            plugin: "blog".to_string(),
            settings: serde_json::json!({}),
        });

        assert_eq!(item_type.entity_type(), "item_type");
        assert_eq!(item_type.id(), "blog");
    }

    #[test]
    fn config_entity_variable() {
        let var = ConfigEntity::Variable {
            key: "site_name".to_string(),
            value: serde_json::json!("My Site"),
        };

        assert_eq!(var.entity_type(), "variable");
        assert_eq!(var.id(), "site_name");

        let (key, value) = var.as_variable().unwrap();
        assert_eq!(key, "site_name");
        assert_eq!(value, &serde_json::json!("My Site"));
    }

    #[test]
    fn config_filter_builder() {
        let filter = ConfigFilter::new()
            .with_field("plugin", "blog")
            .with_limit(10)
            .with_offset(5);

        assert_eq!(filter.field, Some("plugin".to_string()));
        assert_eq!(filter.value, Some("blog".to_string()));
        assert_eq!(filter.limit, Some(10));
        assert_eq!(filter.offset, Some(5));
    }

    #[test]
    fn config_entity_serialization() {
        let entity = ConfigEntity::Variable {
            key: "test".to_string(),
            value: serde_json::json!(42),
        };

        let json = serde_json::to_string(&entity).unwrap();
        assert!(json.contains("variable"), "Expected 'variable' in: {json}");
        assert!(json.contains("test"), "Expected 'test' in: {json}");

        let parsed: ConfigEntity = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.entity_type(), "variable");
    }

    #[test]
    fn config_entity_display() {
        let entity = ConfigEntity::Variable {
            key: "site_name".to_string(),
            value: serde_json::json!("Test"),
        };

        assert_eq!(format!("{entity}"), "variable:site_name");
    }

    /// A [`ConfigStorage`] exposing only `plugins()`, for the tests below:
    /// nothing else here is reachable through [`is_secret_variable_key`].
    struct PluginsOnly(PluginConfigSet);

    #[async_trait]
    impl ConfigStorage for PluginsOnly {
        async fn load(&self, _: &str, _: &str) -> Result<Option<ConfigEntity>> {
            unimplemented!()
        }
        async fn save(&self, _: &ConfigEntity) -> Result<()> {
            unimplemented!()
        }
        async fn delete(&self, _: &str, _: &str) -> Result<bool> {
            unimplemented!()
        }
        async fn list(&self, _: &str, _: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
            unimplemented!()
        }
        fn plugins(&self) -> Option<&PluginConfigSet> {
            Some(&self.0)
        }
    }

    fn storage_with_one_plugin(manifest: &str) -> PluginsOnly {
        let info = crate::plugin::PluginInfo::parse_str(manifest, std::path::Path::new("t.toml"))
            .expect("manifest parses");
        let mut plugins = std::collections::HashMap::new();
        plugins.insert(
            info.name.clone(),
            (info, std::path::PathBuf::from("/does/not/matter")),
        );
        PluginsOnly(PluginConfigSet::from_discovered(plugins))
    }

    /// A key no plugin or [`SECRET_VARIABLE_KEYS`] entry names is not secret.
    #[test]
    fn an_undeclared_key_is_not_secret() {
        let storage =
            storage_with_one_plugin("name = \"demo\"\ndescription = \"d\"\nversion = \"1.0.0\"\n");
        assert!(!is_secret_variable_key(&storage, "plugin.demo.anything"));
        assert!(!is_secret_variable_key(&storage, "plugin.other.anything"));
        // The manifest is at hand and does not declare it, so a credential
        // shaped name does not make runtime state a secret.
        assert!(!is_secret_variable_key(
            &storage,
            "plugin.demo.password_attempts"
        ));
    }

    /// `SECRET_VARIABLE_KEYS` still names a secret with no plugin manifest at
    /// hand (`storage.plugins()` is `None`), and so does a `plugin.*` key
    /// whose own name looks like a credential: a missing manifest must not
    /// let a secret like the Turnstile key export in the clear just because
    /// its plugin is not on disk where this storage looked. A key that does
    /// not look like a credential is left alone, so the fallback stays
    /// narrow rather than treating every unexplained `plugin.*` key as one.
    #[test]
    fn a_credential_shaped_key_is_secret_with_no_plugins_known() {
        struct NoPlugins;
        #[async_trait]
        impl ConfigStorage for NoPlugins {
            async fn load(&self, _: &str, _: &str) -> Result<Option<ConfigEntity>> {
                unimplemented!()
            }
            async fn save(&self, _: &ConfigEntity) -> Result<()> {
                unimplemented!()
            }
            async fn delete(&self, _: &str, _: &str) -> Result<bool> {
                unimplemented!()
            }
            async fn list(&self, _: &str, _: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
                unimplemented!()
            }
        }
        assert!(is_secret_variable_key(&NoPlugins, "smtp_password"));
        assert!(is_secret_variable_key(
            &NoPlugins,
            "plugin.trovato_captcha.turnstile_secret_key"
        ));
        assert!(!is_secret_variable_key(
            &NoPlugins,
            "plugin.trovato_captcha.enabled"
        ));
    }

    /// A `[config.settings.<key>]` entry of type `secret` makes
    /// `plugin.{plugin}.{key}` a secret key; a non-secret setting does not.
    #[test]
    fn a_declared_secret_setting_is_a_secret_key() {
        let storage = storage_with_one_plugin(
            "name = \"demo\"\ndescription = \"d\"\nversion = \"1.0.0\"\n\
             [config.settings.endpoint]\nlabel = \"Endpoint\"\ntype = \"secret\"\n\
             [config.settings.greeting]\nlabel = \"Greeting\"\ntype = \"text\"\n",
        );
        assert!(is_secret_variable_key(&storage, "plugin.demo.endpoint"));
        assert!(!is_secret_variable_key(&storage, "plugin.demo.greeting"));
        assert!(!is_secret_variable_key(&storage, "plugin.demo.undeclared"));
    }

    #[test]
    fn config_entity_language() {
        let lang = ConfigEntity::Language(Language {
            id: "en".to_string(),
            label: "English".to_string(),
            weight: 0,
            is_default: true,
            direction: "ltr".to_string(),
        });

        assert_eq!(lang.entity_type(), "language");
        assert_eq!(lang.id(), "en");
        assert!(lang.as_language().is_some());
        assert_eq!(format!("{lang}"), "language:en");
    }

    /// Verify ConfigEntity::Language survives a JSON round trip.
    #[test]
    fn config_entity_language_json_round_trip() {
        let original = ConfigEntity::Language(Language {
            id: "ar".to_string(),
            label: "Arabic".to_string(),
            weight: 3,
            is_default: false,
            direction: "rtl".to_string(),
        });

        let json = serde_json::to_value(&original).expect("serialize");
        let restored: ConfigEntity = serde_json::from_value(json).expect("deserialize");

        assert_eq!(restored.entity_type(), "language");
        let lang = restored.into_language().expect("into_language");
        assert_eq!(lang.id, "ar");
        assert_eq!(lang.label, "Arabic");
        assert_eq!(lang.weight, 3);
        assert!(!lang.is_default);
        assert_eq!(lang.direction, "rtl");
    }
}
