//! YAML-based config export/import.
//!
//! Exports all config entities to individual YAML files (one per entity)
//! and re-imports them. File naming: `{entity_type}.{id}.yml`.
//!
//! The entity types are the kernel's ([`ENTITY_TYPE_ORDER`]) followed by every
//! table an enabled plugin names under `[config] tables` in its manifest, one
//! file per row (see [`super::plugin_config`]). `site_config` keys that are
//! runtime state ([`super::RUNTIME_STATE_KEYS`]) are neither exported nor
//! imported.
//!
//! No secret is ever exported: a plugin table's secret columns, the
//! [`super::SECRET_VARIABLE_KEYS`] variables, and a `plugin.{plugin}.{setting}`
//! variable a plugin manifest declares `secret` under `[config.settings]`
//! (see [`super::is_secret_variable_key`]) are written as
//! `env:TROVATO_SECRET_...` references, and import resolves them (see
//! [`import_config_with_env`] and [`super::plugin_config`]).
//!
//! Import is idempotent: `ConfigStorage::save()` performs upsert, so
//! re-running import on a partially-imported database converges to the
//! correct state.
//!
//! # Import is all-or-nothing on validation
//!
//! Import validates the whole config set — every file parsed, schema checked,
//! and its references resolved — before it writes anything. If any file in the
//! set fails, [`import_config`] returns [`ConfigImportFailed`] naming every
//! offending file and no write happens at all. A config set is therefore atomic
//! with respect to bad input, and a typo cannot produce a quietly partial
//! import.
//!
//! # Transaction Safety
//!
//! Once validation passes, entities are saved individually rather than in a
//! single database transaction, because [`ConfigStorage`] is a trait that may
//! wrap different backends. A save that fails at that point is still reported
//! as a failure (so the caller exits non-zero), but earlier writes stand; the
//! fix is to re-run the import, which converges because save is an upsert.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, info};
use uuid::Uuid;

use super::plugin_config::{self, PluginRow};
use super::{
    ConfigEntity, ConfigItem, ConfigStorage, RUNTIME_STATE_KEYS, SECRET_VARIABLE_COLUMN,
    SearchFieldConfig, entity_types, is_secret_variable_key,
};
use crate::file::{DEFAULT_UPLOAD_MAX_FILE_SIZE, FileService, format_size};
use crate::gather::types::GatherQuery;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::models::tile::Tile;
use crate::models::tile_store;
use crate::models::{Category, ItemType, Language, Menu, MenuLink, Role, Stage, Tag, UrlAlias};
use trovato_sdk::types::FieldDefinition;

/// Entity type ordering used for both validation and dependency-ordered import.
///
/// A single source of truth: earlier entries are imported first.
/// Categories before tags (FK), item_types before search_field_configs (bundle ref).
///
/// Public because it is also **the** list of config entity types, which
/// `config_admin_coverage_test.rs` walks to assert that every one of them either has
/// an admin screen or is recorded in `KNOWN-ISSUES.md` as deliberately
/// import-only. Adding a type here without deciding which it is fails that test,
/// which is the point.
///
/// Plugin config tables come after all of these, in plugin dependency order;
/// see [`plugin_tables`].
pub const ENTITY_TYPE_ORDER: &[&str] = &[
    // First: enabling a plugin runs its migrations, which create its config
    // tables and may seed kernel config (a gather query, say) that the rest of
    // the set then overrides.
    entity_types::PLUGIN_STATUS,
    entity_types::VARIABLE,
    entity_types::LANGUAGE,
    // Before ROLE: a role may be granted `use <format>` for a format the same
    // set creates.
    entity_types::TEXT_FORMAT,
    entity_types::ROLE,
    entity_types::ITEM_TYPE,
    // After ITEM_TYPE: a lens configuration is checked against its type's
    // fields when it is saved.
    entity_types::LENS,
    entity_types::VOTE_KIND,
    entity_types::CATEGORY,
    entity_types::TAG,
    entity_types::SEARCH_FIELD_CONFIG,
    entity_types::GATHER_QUERY,
    entity_types::STAGE,
    entity_types::URL_ALIAS,
    // Before ITEM and ITEM_TRANSLATION: an item's File field names a file, and
    // the reference index records only files that exist when the item is saved.
    entity_types::FILE,
    entity_types::ITEM,
    // Before TILE and MENU_LINK: a link with no menu here is given one, whose
    // label would then be a guess at the file's.
    entity_types::MENU,
    entity_types::TILE,
    entity_types::MENU_LINK,
    // After ITEM, TILE and MENU_LINK: a translation names the item it translates,
    // which a tile's and a link's is too, so a config set that ships both imports in one
    // pass.
    entity_types::ITEM_TRANSLATION,
];

/// Where an import keeps the variables it saves after the items: a name no
/// entity type and no plugin table has.
const THEME_IMAGE_VARIABLES: &str = "variable (theme images)";

/// Maximum config file size (10 MB). Files exceeding this are skipped during import
/// to prevent unbounded memory allocation from malicious or accidental large files.
const MAX_CONFIG_FILE_SIZE: u64 = 10 * 1024 * 1024;

/// Characters that are invalid in filenames on Windows/NTFS.
/// Rejected by [`validate_entity_id_for_filename`] for cross-platform portability.
const WINDOWS_INVALID_CHARS: &[char] = &[':', '*', '?', '"', '<', '>', '|'];

/// Role with its permissions, for export/import.
///
/// The `role` config entity is the `Role` row, which does not carry permissions:
/// they are `role_permissions` rows. That made `config import` able to create a
/// role and unable to grant it anything, so a role arrived able to do nothing and
/// the tutorial's role files listed their intended permissions in comments.
///
/// `permissions` is an `Option` on purpose, and the distinction matters:
///
/// - **absent** — the file says nothing about permissions, so the role's existing
///   grants are left alone. Every role file written before this existed is in this
///   case, and treating it as "revoke everything" would mean an import silently
///   stripping a site's permissions.
/// - **present, including `[]`** — the file is authoritative and the role ends up
///   holding exactly that set.
///
/// Export always writes the key, so an exported role round-trips authoritatively.
#[derive(Serialize, Deserialize)]
struct RoleExport {
    #[serde(flatten)]
    role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permissions: Option<Vec<String>>,
}

/// Tag with hierarchy parents for export/import.
#[derive(Serialize, Deserialize)]
struct TagExport {
    #[serde(flatten)]
    tag: Tag,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parents: Vec<Uuid>,
    /// The fields its tag type has beyond a tag's own, only when it has any
    /// (BG11 part 13): a file of a tag without them is as before. A file
    /// without the key leaves the stored ones as they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fields: Option<serde_json::Map<String, serde_json::Value>>,
}

/// A category with its tag type for export/import.
#[derive(Serialize, Deserialize)]
struct CategoryExport {
    #[serde(flatten)]
    category: Category,
    /// The type of its tags, only when it is not `tag`: a file of any other
    /// category is as before. A file without the key leaves the type of a stored
    /// category as it is, and means `tag` for a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag_type: Option<String>,
}

/// Gather query YAML representation.
///
/// The `definition` and `display` fields are stored as opaque JSON values
/// rather than the typed structs. This avoids YAML tag issues with complex
/// serde enum types (e.g., `ContextualValue::UrlArg` serializes as a YAML
/// `!url_arg` tag that doesn't round-trip through standard YAML parsers).
#[derive(Serialize, Deserialize)]
struct GatherQueryExport {
    query_id: String,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    definition: serde_json::Value,
    display: serde_json::Value,
    plugin: String,
}

/// Variable YAML representation (shared between export and import).
///
/// The `key` field is intentionally stored in both the filename and the file
/// content. This redundancy enables filename-content ID consistency checks
/// on import (`read_and_validate_files` warns if they disagree).
#[derive(Serialize, Deserialize)]
struct VarYaml {
    key: String,
    value: serde_json::Value,
}

/// Result summary for config export/import operations.
#[derive(Debug, Default)]
pub struct ConfigOpResult {
    pub counts: BTreeMap<String, usize>,
    pub warnings: Vec<String>,
    /// Files an import into one site skipped, each named in a warning.
    pub skipped: usize,
    /// Entities an import into one site, or [`import_changed_config`], found
    /// already stored as the file says, so left alone.
    pub unchanged: usize,
    /// Per entity type, the ids an import into one site replaced because
    /// another site holds them.
    pub remapped: BTreeMap<String, usize>,
    /// On a dry run, every change the import would make to the item types
    /// it names ([`super::preview::item_type_changes`]).
    pub changes: Vec<super::preview::TypeChange>,
}

impl ConfigOpResult {
    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }
}

/// One config file that could not be applied, and why.
#[derive(Debug, Clone)]
pub struct ConfigImportFailure {
    /// The config file the failure belongs to.
    pub filename: String,
    /// What went wrong, with enough detail to fix the file.
    pub error: String,
}

/// Every failure from a single [`import_config`] run.
///
/// This is the error type of a failed import, deliberately: a failure that is
/// only a warning in a success result is a failure an operator can miss, and
/// for entity types whose sole management path is `config import` — roles and
/// stages — missing it means the entity silently never arrives. Returning an
/// error makes the CLI exit non-zero, and `Display` lists every offending file
/// rather than only the first.
#[derive(Debug)]
pub struct ConfigImportFailed {
    /// Every file that failed, in the order they were validated or saved.
    pub failures: Vec<ConfigImportFailure>,
    /// What was written before the failure was reported. Empty when validation
    /// failed, because validation completes before the first write.
    pub imported: BTreeMap<String, usize>,
}

impl ConfigImportFailed {
    /// Total number of entities written before the failure was reported.
    pub fn imported_total(&self) -> usize {
        self.imported.values().sum()
    }
}

impl std::fmt::Display for ConfigImportFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.failures.len();
        let written = self.imported_total();
        if written == 0 {
            write!(
                f,
                "config import failed: {n} file(s) did not validate, nothing was written"
            )?;
        } else {
            write!(
                f,
                "config import failed: {n} file(s) could not be saved; {written} entities were \
                 written before that and remain — re-run the import once the files below are fixed"
            )?;
        }
        for failure in &self.failures {
            write!(f, "\n  {}: {}", failure.filename, failure.error)?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigImportFailed {}

/// Generate the filename for a config entity.
fn entity_filename(entity_type: &str, id: &str) -> String {
    format!("{entity_type}.{id}.yml")
}

/// Validate that an entity ID is safe for use in a filename.
///
/// Rejects IDs containing path separators, parent-directory references,
/// null bytes, or characters invalid on Windows/NTFS — ensuring exported
/// files are portable and version-control friendly.
fn validate_entity_id_for_filename(id: &str) -> Result<()> {
    if id.is_empty() {
        anyhow::bail!("entity ID is empty");
    }
    if id.contains('/') || id.contains('\\') || id.contains('\0') {
        anyhow::bail!("entity ID contains path separator or null byte: {id}");
    }
    if id.contains("..") {
        anyhow::bail!("entity ID contains '..': {id}");
    }
    if let Some(c) = id.chars().find(|c| WINDOWS_INVALID_CHARS.contains(c)) {
        anyhow::bail!("entity ID contains character '{c}' invalid on Windows: {id}");
    }
    if id.starts_with('.') || id.ends_with('.') {
        anyhow::bail!("entity ID must not start or end with '.': {id}");
    }
    if id != id.trim() {
        anyhow::bail!("entity ID has leading/trailing whitespace: {id}");
    }
    Ok(())
}

/// Every plugin config table `storage` knows of, as `(plugin, table)`, in
/// import order. Tables with a problem (see
/// [`plugin_config::PluginConfigSet::problems`]) are left out.
pub fn plugin_tables(storage: &dyn ConfigStorage) -> Vec<(String, String)> {
    let Some(plugins) = storage.plugins() else {
        return Vec::new();
    };
    let bad: HashSet<String> = plugins
        .problems(ENTITY_TYPE_ORDER)
        .into_iter()
        .map(|(table, _)| table)
        .collect();
    plugins
        .tables()
        .into_iter()
        .filter(|(_, table)| !bad.contains(table))
        .collect()
}

/// Parse entity type and ID from a config filename.
///
/// Returns `None` if the filename doesn't match the expected pattern
/// or the entity type prefix is neither a kernel type nor one of
/// `plugin_tables`.
fn parse_config_filename<'a>(
    filename: &'a str,
    plugin_tables: &[String],
) -> Option<(&'a str, &'a str)> {
    let stem = filename
        .strip_suffix(".yml")
        .or_else(|| filename.strip_suffix(".yaml"))?;

    // Find the first dot to split entity_type from id.
    let dot_pos = stem.find('.')?;
    let entity_type = &stem[..dot_pos];
    let id = &stem[dot_pos + 1..];

    if id.is_empty() {
        return None;
    }

    if !ENTITY_TYPE_ORDER.contains(&entity_type) && !plugin_tables.iter().any(|t| t == entity_type)
    {
        return None;
    }

    Some((entity_type, id))
}

/// Serialize a config entity to YAML. Returns `None` and records a warning on failure.
fn serialize_entity(entity: &ConfigEntity, warnings: &mut Vec<String>) -> Option<String> {
    let id = entity.id();
    let result = match entity {
        ConfigEntity::ItemType(it) => serde_yml::to_string(it),
        ConfigEntity::Category(c) => serde_yml::to_string(c),
        ConfigEntity::SearchFieldConfig(sfc) => serde_yml::to_string(sfc),
        ConfigEntity::Variable { key, value } => serde_yml::to_string(&VarYaml {
            key: key.clone(),
            value: value.clone(),
        }),
        ConfigEntity::Language(lang) => serde_yml::to_string(lang),
        ConfigEntity::ItemTranslation(t) => serde_yml::to_string(t),
        ConfigEntity::GatherQuery(q) => {
            let export = GatherQueryExport {
                query_id: q.query_id.clone(),
                label: q.label.clone(),
                description: q.description.clone(),
                definition: serde_json::to_value(&q.definition).unwrap_or_default(),
                display: serde_json::to_value(&q.display).unwrap_or_default(),
                plugin: q.plugin.clone(),
            };
            serde_yml::to_string(&export)
        }
        ConfigEntity::UrlAlias(a) => serde_yml::to_string(a),
        ConfigEntity::Item(i) => serde_yml::to_string(i),
        // Roles need their permissions — callers must use serialize_role_entity.
        ConfigEntity::Role(role) => {
            warnings.push(format!(
                "serialize_entity called for role {} — use serialize_role_entity instead",
                role.id
            ));
            return None;
        }
        ConfigEntity::Stage(s) => serde_yml::to_string(s),
        ConfigEntity::Tile(t) => serde_yml::to_string(t),
        ConfigEntity::Menu(m) => serde_yml::to_string(m),
        ConfigEntity::MenuLink(m) => serde_yml::to_string(m),
        ConfigEntity::TextFormat(f) => serde_yml::to_string(f),
        ConfigEntity::Lens(l) => serde_yml::to_string(l),
        ConfigEntity::VoteKind(k) => serde_yml::to_string(k),
        // The bytes are written beside it by `export_config`; `data` is never
        // serialized.
        ConfigEntity::File(f) => serde_yml::to_string(f),
        ConfigEntity::PluginStatus(p) => serde_yml::to_string(p),
        // The file is the row: its table and id are in the file name.
        ConfigEntity::PluginRow(r) => serde_yml::to_string(&r.row),
        // Tags need parent hierarchy — callers must use serialize_tag_entity.
        ConfigEntity::Tag(tag) => {
            warnings.push(format!(
                "serialize_entity called for tag {} — use serialize_tag_entity instead",
                tag.id
            ));
            return None;
        }
    };
    match result {
        Ok(yaml) => Some(yaml),
        Err(e) => {
            warnings.push(format!(
                "failed to serialize {} {id}: {e}",
                entity.entity_type()
            ));
            None
        }
    }
}

/// Serialize a role with its permissions to YAML.
///
/// The permissions are always written, including as an empty list: an exported
/// role is meant to be authoritative on re-import, and an omitted key means
/// "leave the grants alone" (see [`RoleExport`]).
fn serialize_role_entity(
    role: &Role,
    permissions: Vec<String>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let export = RoleExport {
        role: role.clone(),
        permissions: Some(permissions),
    };
    match serde_yml::to_string(&export) {
        Ok(yaml) => Some(yaml),
        Err(e) => {
            warnings.push(format!("failed to serialize role {}: {e}", role.id));
            None
        }
    }
}

/// Serialize a tag entity with parent hierarchy to YAML.
fn serialize_tag_entity(
    tag: &Tag,
    parent_ids: Vec<Uuid>,
    fields: Option<serde_json::Map<String, serde_json::Value>>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let export = TagExport {
        tag: tag.clone(),
        parents: parent_ids,
        fields,
    };
    match serde_yml::to_string(&export) {
        Ok(yaml) => Some(yaml),
        Err(e) => {
            warnings.push(format!("failed to serialize tag {}: {e}", tag.id));
            None
        }
    }
}

/// Serialize a category with its tag type, written when it is not `tag`.
fn serialize_category_entity(
    category: &Category,
    tag_type: Option<String>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let export = CategoryExport {
        category: category.clone(),
        tag_type: tag_type.filter(|t| t != crate::content::tag_kind::TAG_TYPE),
    };
    match serde_yml::to_string(&export) {
        Ok(yaml) => Some(yaml),
        Err(e) => {
            warnings.push(format!("failed to serialize category {}: {e}", category.id));
            None
        }
    }
}

/// Remove stale config files from a directory after export.
///
/// Only removes files that match the config filename pattern
/// (`{entity_type}.{id}.yml` or `.yaml`) and are NOT in the `keep` set.
/// Non-config files and freshly-written exports are preserved.
/// Since export always writes `.yml`, any `.yaml` variants are treated as stale.
///
/// Deletion failures are collected as warnings (not fatal) because
/// the export itself has already succeeded by the time this runs.
async fn clean_stale_yml_files(
    dir: &Path,
    keep: &HashSet<String>,
    plugin_tables: &[String],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut entries = tokio::fs::read_dir(dir)
        .await
        .with_context(|| format!("failed to read directory {}", dir.display()))?;

    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && parse_config_filename(name, plugin_tables).is_some()
            && !keep.contains(name)
            && let Err(e) = tokio::fs::remove_file(&path).await
        {
            warnings.push(format!(
                "failed to remove stale file {}: {e}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Export config entities to YAML files in the given directory: in a site's scope
/// that site's own, and otherwise the main site's and the network's, with a warning
/// for each other site naming the command that exports it.
///
/// All exported files use the `.yml` extension. When `clean` is true, removes
/// stale config files (both `.yml` and `.yaml`) from the directory *after*
/// writing new exports. Only files matching the config filename pattern that
/// were not written in this export are removed — this prevents data loss if
/// the export partially fails.
pub async fn export_config(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    dir: &Path,
    clean: bool,
) -> Result<ConfigOpResult> {
    info!(dir = %dir.display(), clean, "Starting config export");

    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("failed to create directory {}", dir.display()))?;

    let mut result = ConfigOpResult::default();
    let mut written_files: HashSet<String> = HashSet::new();
    // Byte paths already used by an exported file entity, so two files with
    // the same name do not overwrite each other.
    let mut written_paths: HashSet<String> = HashSet::new();

    // The kernel's types, then the config tables of every enabled plugin.
    let all_plugin_tables = plugin_tables(storage);
    if let Some(plugins) = storage.plugins() {
        for (_, problem) in plugins.problems(ENTITY_TYPE_ORDER) {
            result.warnings.push(format!("not exported: {problem}"));
        }
    }
    let enabled: HashSet<String> = crate::plugin::status::get_enabled_names(pool)
        .await
        .context("failed to read which plugins are enabled")?
        .into_iter()
        .collect();
    let mut order: Vec<String> = ENTITY_TYPE_ORDER.iter().map(|t| t.to_string()).collect();
    order.extend(
        all_plugin_tables
            .iter()
            .filter(|(plugin, _)| enabled.contains(plugin))
            .map(|(_, table)| table.clone()),
    );
    let table_names: Vec<String> = all_plugin_tables.into_iter().map(|(_, t)| t).collect();
    // `(table, column)` pairs already warned about, so a table of a thousand
    // rows warns once.
    let mut undeclared: HashSet<(String, String)> = HashSet::new();

    // An export of one site (`--site`) writes that site's own rows alone, and
    // any other the main site's.
    let site = crate::tenant_scope::site_host_tenant();
    for entity_type in &order {
        let entity_type = entity_type.as_str();
        let mut entities = storage
            .list(entity_type, None)
            .await
            .with_context(|| format!("failed to list {entity_type} entities"))?;
        if let Some(site) = site {
            entities = site_rows(
                storage,
                pool,
                site,
                entity_type,
                entities,
                &mut result.warnings,
            )
            .await?;
        } else {
            entities = of_the_main_site(storage, pool, entity_type, entities).await?;
        }
        // The added fields of the tags, a thousand tags a statement.
        let mut tag_fields = HashMap::new();
        if entity_type == entity_types::TAG {
            let ids: Vec<Uuid> = entities
                .iter()
                .filter_map(|e| e.as_tag().map(|t| t.id))
                .collect();
            for batch in ids.chunks(1000) {
                match Tag::extra_fields(pool, batch).await {
                    Ok(found) => tag_fields.extend(found),
                    Err(e) => result
                        .warnings
                        .push(format!("failed to get the fields of tags: {e}")),
                }
            }
        }

        // The tag types of the categories. An export without one would be read as
        // one of plain tags, so a failure ends it.
        let mut tag_types = HashMap::new();
        if entity_type == entity_types::CATEGORY {
            let ids: Vec<String> = entities.iter().map(ConfigEntity::id).collect();
            tag_types = tag_types_of(pool, &ids).await?;
        }

        let mut count = 0usize;

        for mut entity in entities {
            let id = entity.id();

            // Runtime state is not configuration.
            if let ConfigEntity::Variable { key, .. } = &entity
                && RUNTIME_STATE_KEYS.contains(&key.as_str())
            {
                continue;
            }

            // A secret is never written: its reference, or nothing when empty.
            if !redact_for_export(storage, &mut entity, &mut undeclared, &mut result.warnings) {
                continue;
            }

            // A record gather is written as it runs: a field its record type
            // does not declare, stored before saving refused one, is dropped,
            // since an import would refuse it.
            if let (ConfigEntity::GatherQuery(q), Some(plugins)) = (&mut entity, storage.plugins())
            {
                for removed in crate::gather::GatherService::strip_undeclared_record_fields(
                    &mut q.definition,
                    &|name| plugins.record_type(name),
                ) {
                    result.warnings.push(format!(
                        "gather query '{id}' exported without a field: {removed}"
                    ));
                }
            }

            // A gather no import would accept (a plugin migration can seed one
            // over a table gathers may not read) would only make the set fail.
            if let ConfigEntity::GatherQuery(q) = &entity {
                let errors = crate::gather::GatherService::validate_definition(&q.definition);
                if !errors.is_empty() {
                    result.warnings.push(format!(
                        "not exported: gather query '{id}' is invalid, so no import would accept \
                         it: {}",
                        errors.join("; ")
                    ));
                    continue;
                }
            }

            if let Err(e) = validate_entity_id_for_filename(&id) {
                result
                    .warnings
                    .push(format!("skipping {entity_type} with unsafe ID: {e}"));
                continue;
            }

            let filename = entity_filename(entity_type, &id);
            let path = dir.join(&filename);

            let yaml = match &entity {
                ConfigEntity::Tag(tag) => {
                    let parent_ids = match Tag::get_parents(pool, tag.id).await {
                        Ok(p) => p.into_iter().map(|t| t.id).collect(),
                        Err(e) => {
                            result
                                .warnings
                                .push(format!("failed to get parents for tag {id}: {e}"));
                            Vec::new()
                        }
                    };
                    let fields = tag_fields.remove(&tag.id);
                    match serialize_tag_entity(tag, parent_ids, fields, &mut result.warnings) {
                        Some(yaml) => yaml,
                        None => continue,
                    }
                }
                ConfigEntity::Category(category) => {
                    let tag_type = tag_types.remove(&category.id).map(|(name, _)| name);
                    match serialize_category_entity(category, tag_type, &mut result.warnings) {
                        Some(yaml) => yaml,
                        None => continue,
                    }
                }
                ConfigEntity::Role(role) => {
                    let permissions = match Role::get_permissions(pool, role.id).await {
                        Ok(permissions) => permissions,
                        Err(e) => {
                            result
                                .warnings
                                .push(format!("failed to get permissions for role {id}: {e}"));
                            Vec::new()
                        }
                    };
                    match serialize_role_entity(role, permissions, &mut result.warnings) {
                        Some(yaml) => yaml,
                        None => continue,
                    }
                }
                ConfigEntity::File(file) => {
                    match export_file_bytes(dir, file, &mut written_paths).await {
                        Ok(exported) => {
                            match serialize_entity(
                                &ConfigEntity::File(exported),
                                &mut result.warnings,
                            ) {
                                Some(yaml) => yaml,
                                None => continue,
                            }
                        }
                        Err(e) => {
                            result.warnings.push(format!("skipping file {id}: {e:#}"));
                            continue;
                        }
                    }
                }
                other => match serialize_entity(other, &mut result.warnings) {
                    Some(yaml) => yaml,
                    None => continue,
                },
            };

            match tokio::fs::write(&path, &yaml).await {
                Ok(()) => {
                    count += 1;
                    written_files.insert(filename);
                }
                Err(e) => {
                    result
                        .warnings
                        .push(format!("failed to write {}: {e}", path.display()));
                }
            }
        }

        if count > 0 {
            debug!(entity_type, count, "Exported entity type");
            result.counts.insert(entity_type.to_string(), count);
        }
    }

    if clean
        && let Err(e) =
            clean_stale_yml_files(dir, &written_files, &table_names, &mut result.warnings).await
    {
        result
            .warnings
            .push(format!("failed to clean stale files: {e}"));
    }

    if site.is_none() {
        result
            .warnings
            .extend(exports_of_other_sites(pool, dir).await?);
    }

    if result.total() == 0 {
        info!("No config entities found in database");
    }

    info!(total = result.total(), "Config export complete");

    Ok(result)
}

/// Replace every secret `entity` holds with its `env:` reference, before it is
/// written. Returns `false` when the entity should not be written at all: a
/// secret variable whose value is empty.
///
/// A plugin row's secret columns are the ones its manifest declares under
/// `[config] secret_columns`, and any other whose name looks like a
/// credential ([`plugin_config::looks_like_credential`]); the second kind is
/// redacted all the same, with a warning that the manifest should say so.
fn redact_for_export(
    storage: &dyn ConfigStorage,
    entity: &mut ConfigEntity,
    undeclared: &mut HashSet<(String, String)>,
    warnings: &mut Vec<String>,
) -> bool {
    match entity {
        ConfigEntity::Variable { key, value } if is_secret_variable_key(storage, key) => {
            if plugin_config::is_empty_secret(Some(value)) {
                return false;
            }
            *value = serde_json::Value::String(format!(
                "env:{}",
                plugin_config::secret_env_name(entity_types::VARIABLE, key, SECRET_VARIABLE_COLUMN)
            ));
            true
        }
        ConfigEntity::PluginRow(row) => {
            let declared = storage
                .plugins()
                .map(|p| p.secret_columns(&row.table))
                .unwrap_or_default();
            let secret = plugin_config::secret_columns_of(&declared, &row.row);
            for column in secret.iter().filter(|c| !declared.contains(c)) {
                if undeclared.insert((row.table.clone(), column.clone())) {
                    warnings.push(format!(
                        "table '{}' column '{column}' looks like a credential, so it was \
                         exported as a reference; its plugin should name it under \
                         [config] secret_columns",
                        row.table
                    ));
                }
            }
            plugin_config::redact_row(&row.table, &row.id, &secret, &mut row.row);
            true
        }
        _ => true,
    }
}

/// Write a file entity's bytes under `dir`, at `files/<sanitized filename>`,
/// or `files/<id>_<sanitized filename>` when another file took that name.
/// Returns the entity with the `path` it was written to.
async fn export_file_bytes(
    dir: &Path,
    file: &super::ConfigFile,
    written_paths: &mut HashSet<String>,
) -> Result<super::ConfigFile> {
    let data = file
        .data
        .as_deref()
        .context("its bytes could not be read from file storage")?;
    let safe = crate::file::service::sanitize_filename(&file.filename);
    let mut rel = format!("files/{safe}");
    if written_paths.contains(&rel) {
        rel = format!("files/{}_{safe}", file.id.simple());
    }
    tokio::fs::create_dir_all(dir.join("files"))
        .await
        .context("failed to create the files directory")?;
    tokio::fs::write(dir.join(&rel), data)
        .await
        .with_context(|| format!("failed to write {rel}"))?;
    written_paths.insert(rel.clone());
    let mut exported = file.clone();
    exported.path = rel;
    exported.data = None;
    Ok(exported)
}

/// Import config entities from YAML files in the given directory.
///
/// Validate first, then apply:
/// 1. **Parse pass**: every `.yml` file in the set is read, parsed and schema
///    checked against its config entity type.
/// 2. **Reference pass**: every reference an entity makes (a tag's category, a
///    search field config's bundle, a tag's parents) is resolved against the
///    import set and, failing that, the database. Reads only.
/// 3. **Save pass**: parsed entities are written to storage in dependency order.
///
/// If any file fails phase 1 or 2, this returns [`ConfigImportFailed`] naming
/// every failure and **nothing is written**. That makes a config set atomic with
/// respect to bad input: a single typo can no longer produce a partial import
/// that reports success. A failure in phase 3 is also reported as an error, but
/// earlier writes in that phase stand — see the module docs on transaction
/// safety — so the fix is to re-run once the named files are corrected.
///
/// When `dry_run` is true, phases 1 and 2 run and phase 3 is skipped, which
/// makes `--dry-run` a true preflight for the whole set.
///
/// Import is idempotent — `ConfigStorage::save()` performs upsert, so
/// re-running import on a partially-imported database converges correctly.
///
/// A secret (a plugin table's secret column, a [`super::SECRET_VARIABLE_KEYS`]
/// variable) is resolved in phase 2 from the process environment: see
/// [`import_config_with_env`].
pub async fn import_config(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    dir: &Path,
    dry_run: bool,
) -> Result<ConfigOpResult> {
    let env = |name: &str| std::env::var(name).ok();
    import_config_with_env(storage, pool, dir, dry_run, &env).await
}

/// [`import_config`], leaving out every entity already stored exactly as its
/// file says, as an import into one site always does: a second import of the
/// same set counts them all as `unchanged` and writes nothing. A role is
/// always written: it has no exported form here to compare with.
pub async fn import_changed_config(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    dir: &Path,
    dry_run: bool,
) -> Result<ConfigOpResult> {
    let env = |name: &str| std::env::var(name).ok();
    import_set(storage, pool, dir, dry_run, &env, true).await
}

/// Where import reads a secret's `TROVATO_SECRET_*` variable from.
pub type SecretLookup = dyn Fn(&str) -> Option<String> + Send + Sync;

/// [`import_config`], reading secrets through `env` rather than the process
/// environment.
///
/// Each secret is resolved before anything is written, first match wins:
///
/// 1. the target already holds a non-empty value for it: kept, untouched;
/// 2. the file holds `env:TROVATO_SECRET_...` and `env` has that variable: its
///    value is stored (hashed first for a column ending in `_hash`);
/// 3. otherwise the file fails, naming the variable to set, and nothing is
///    written.
///
/// A file holding a secret in the clear fails whatever the target holds, so a
/// set exported before secrets were redacted cannot write one back.
pub async fn import_config_with_env(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    dir: &Path,
    dry_run: bool,
    env: &SecretLookup,
) -> Result<ConfigOpResult> {
    import_set(storage, pool, dir, dry_run, env, false).await
}

/// Tells the storage which files an import brought once it ends, however it
/// does ([`ConfigStorage::forget_files`]).
struct BroughtFiles<'a> {
    storage: &'a dyn ConfigStorage,
    files: Vec<Uuid>,
}

impl Drop for BroughtFiles<'_> {
    fn drop(&mut self) {
        self.storage.forget_files(&self.files);
    }
}

/// Tells the storage that the import of the lenses it was told of has ended,
/// however it does ([`ConfigStorage::forget_lenses`]).
struct ComingLenses<'a> {
    storage: &'a dyn ConfigStorage,
    names: BTreeSet<String>,
}

impl Drop for ComingLenses<'_> {
    fn drop(&mut self) {
        self.storage.forget_lenses(&self.names);
    }
}

/// Load what checking the lenses of `parsed` reads, which a command's process has
/// not, and tell the storage their names, until the answer is dropped: one may
/// name another, in any order.
async fn expect_lenses<'a>(
    storage: &'a dyn ConfigStorage,
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
) -> Result<ComingLenses<'a>> {
    let all = |entity_type: &str| parsed.get(entity_type).into_iter().flatten();
    let names: BTreeSet<String> = all(entity_types::LENS)
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Lens(lens) => Some(lens.lens.clone()),
            _ => None,
        })
        .collect();
    if !names.is_empty() {
        let statuses: Vec<_> = all(entity_types::PLUGIN_STATUS)
            .filter_map(|pe| match &pe.entity {
                ConfigEntity::PluginStatus(status) => Some(status.clone()),
                _ => None,
            })
            .collect();
        let enabled = plugin_config::enabled_after(pool, &statuses).await?;
        storage.expect_lenses(&names, &enabled).await?;
    }
    Ok(ComingLenses { storage, names })
}

/// The import itself; `skip_unchanged` leaves out what is stored already
/// ([`import_changed_config`]).
async fn import_set(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    dir: &Path,
    dry_run: bool,
    env: &SecretLookup,
    skip_unchanged: bool,
) -> Result<ConfigOpResult> {
    info!(
        log_type = "config",
        dir = %dir.display(),
        dry_run,
        "Starting config import"
    );

    let mut result = ConfigOpResult::default();
    let mut failures: Vec<ConfigImportFailure> = Vec::new();

    // Phase 1: read, parse and schema check every file. No write happens until
    // the whole set has passed, so one bad file cannot leave a half-applied
    // config behind.
    // Every declared table, including one whose declaration has a problem: its
    // files are recognized so that validation can fail them by name.
    let mut table_names: Vec<String> = storage
        .plugins()
        .map(|p| p.tables().into_iter().map(|(_, t)| t).collect())
        .unwrap_or_default();
    let mut seen = HashSet::new();
    table_names.retain(|t| seen.insert(t.clone()));
    let mut parsed = read_and_validate_files_within(
        dir,
        &table_names,
        &mut result.warnings,
        &mut failures,
        storage.upload_ceiling(),
        &mut result.skipped,
    )
    .await?;
    let site = crate::tenant_scope::site_host_tenant();
    name_menus_as_now(pool, site, &mut parsed).await?;
    if let Some(site) = site {
        remap_ids(storage, pool, site, &mut parsed, &mut result, &mut failures).await?;
        narrow_to_site(storage, pool, site, &mut parsed, &mut result, &mut failures).await?;
    } else {
        leave_other_sites_tags(pool, &mut parsed, &mut result.warnings).await?;
        leave_other_sites_stages(pool, &mut parsed, &mut result.warnings).await?;
        refuse_parents_of_other_sites(pool, &parsed, &mut failures).await?;
    }
    refuse_stages_of_other_sites(pool, site, &mut parsed, &mut failures).await?;
    let parsed_total: usize = parsed.values().map(|v| v.len()).sum();
    debug!(
        files = parsed_total,
        failures = failures.len(),
        warnings = result.warnings.len(),
        "Parse pass complete"
    );

    // Phase 2: resolve every reference the set makes, before writing anything.
    validate_category_tag_types(pool, &parsed, &mut failures).await?;
    validate_references(storage, pool, &mut parsed, &mut failures).await;
    validate_tag_slugs(pool, &parsed, &mut failures).await?;
    if site.is_none() {
        warn_of_other_sites_categories(pool, &parsed, &mut result.warnings).await?;
    }
    let coming_lenses = expect_lenses(storage, pool, &parsed).await?;
    validate_lenses(
        storage,
        pool,
        &coming_lenses.names,
        &mut parsed,
        &mut result,
        &mut failures,
    )
    .await?;
    validate_gather_feeds(storage, &parsed, &mut failures).await;
    validate_record_gather_fields(storage, &parsed, &mut failures);
    validate_gather_providers(&parsed, &mut failures);
    validate_plugins(storage, pool, &parsed, &mut result.warnings, &mut failures).await;
    validate_removed_fields(pool, &parsed, &mut failures).await;
    validate_tiles(pool, &parsed, &mut failures).await;
    // An `env:` value is the operator's, never resolved into a site's row.
    let no_env = |_: &str| None;
    let env: &SecretLookup = if site.is_some() { &no_env } else { env };
    resolve_secrets(storage, pool, &mut parsed, env, &mut failures).await;

    if !failures.is_empty() {
        return Err(ConfigImportFailed {
            failures,
            imported: BTreeMap::new(),
        }
        .into());
    }

    // The main menu a site was made with gives way to one the set brings.
    // Read off the whole set, unchanged files included.
    let mut main_menu = crate::services::site_menu::Replacement::default();
    for pe in parsed.values().flatten() {
        match &pe.entity {
            ConfigEntity::MenuLink(link) => main_menu.link(link),
            ConfigEntity::Tile(tile) => main_menu.tile(tile),
            _ => {}
        }
    }

    // The links of the set, those it finds stored as they are too: two of them may
    // be drawn with one path.
    let set_links: Vec<Uuid> = parsed
        .get(entity_types::MENU_LINK)
        .into_iter()
        .flatten()
        .filter_map(|pe| pe.entity.id().parse().ok())
        .collect();

    if site.is_some() || skip_unchanged {
        drop_unchanged(storage, pool, &mut parsed, &mut result).await?;
    }

    if dry_run {
        for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
            if let Some(item_type) = pe.entity.as_item_type() {
                result
                    .changes
                    .extend(super::preview::item_type_changes(pool, item_type).await?);
            }
        }
        for (entity_type, entities) in &parsed {
            if !entities.is_empty() {
                result.counts.insert(entity_type.clone(), entities.len());
            }
        }
        info!(total = result.total(), "Config import dry run complete");
        return Ok(result);
    }

    main_menu
        .apply(
            pool,
            site.unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID),
        )
        .await?;

    // Phase 3: save in dependency order. Everything here has already been
    // validated, so a failure means the storage layer rejected a valid entity.
    let mut tag_parents: Vec<(String, Uuid, Vec<Uuid>)> = Vec::new();
    let mut tag_fields: Vec<(String, Uuid, serde_json::Map<String, serde_json::Value>)> =
        Vec::new();
    // Each imported tag, and whether it was there before the import.
    let mut saved_tags: Vec<(Uuid, bool)> = Vec::new();
    let mut role_grants: Vec<(String, Uuid, Vec<String>)> = Vec::new();

    // Theme settings naming uploaded images are checked against the media
    // items they name, which the same set may hold: they are saved after ITEM.
    if let Some(variables) = parsed.get_mut(entity_types::VARIABLE) {
        let (images, others): (Vec<_>, Vec<_>) = std::mem::take(variables).into_iter().partition(
            |pe| matches!(&pe.entity, ConfigEntity::Variable { key, value } if crate::theme::uploads::names_images(key, value)),
        );
        *variables = others;
        if !images.is_empty() {
            parsed.insert(THEME_IMAGE_VARIABLES.to_string(), images);
        }
    }
    let order: Vec<&str> = ENTITY_TYPE_ORDER
        .iter()
        .flat_map(|entity_type| {
            let then = (*entity_type == entity_types::ITEM).then_some(THEME_IMAGE_VARIABLES);
            [Some(*entity_type), then]
        })
        .flatten()
        .chain(table_names.iter().map(String::as_str))
        .collect();
    let mut migrated = false;
    let _brought = BroughtFiles {
        storage,
        files: parsed
            .get(entity_types::FILE)
            .into_iter()
            .flatten()
            .filter_map(|pe| pe.entity.id().parse().ok())
            .collect(),
    };
    for entity_type in order {
        // Once the plugins are enabled or disabled as the set says, bring the
        // enabled ones' tables up to date, as the server would at boot, so
        // their rows have somewhere to go. Not from one site's import, which
        // enables nothing and changes no network schema.
        if entity_type != entity_types::PLUGIN_STATUS
            && site.is_none()
            && !migrated
            && let Some(plugins) = storage.plugins()
        {
            migrated = true;
            if let Err(e) = plugins.migrate_enabled(pool).await {
                failures.push(ConfigImportFailure {
                    filename: "(plugin migrations)".to_string(),
                    error: format!("{e:#}"),
                });
                break;
            }
        }

        let Some(entities) = parsed.get(entity_type) else {
            continue;
        };
        // Again, for the plugins as the set left them: a tap called meanwhile had
        // loaded those of before. Much is written by now, so a failure is these
        // files' own.
        if entity_type == entity_types::LENS && !entities.is_empty() {
            let prepared = match plugin_config::enabled_after(pool, &[]).await {
                Ok(enabled) => storage.expect_lenses(&coming_lenses.names, &enabled).await,
                Err(e) => Err(e),
            };
            if let Err(e) = prepared {
                for pe in entities {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!("not written: {e:#}"),
                    });
                }
                continue;
            }
        }
        // The taps a tag, a stage or a translation calls are loaded before the
        // first one is written; when they cannot be, those files are not
        // written.
        if !entities.is_empty()
            && let Err(e) = storage.prepare_taps(entity_type).await
        {
            for pe in entities {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!("not written: {e:#}"),
                });
            }
            continue;
        }

        // A link names its parent by id, and the parents of a set are checked where
        // it is written, so parents come first. The group arrives
        // sorted by filename, which says nothing about tree order. A plugin is
        // enabled after the plugins it depends on, which enabling checks.
        let ordered: Vec<&ParsedEntity> = if entity_type == entity_types::MENU_LINK {
            order_menu_links_parents_first(entities)
        } else if entity_type == entity_types::PLUGIN_STATUS {
            order_plugins_dependencies_first(entities, |name| {
                storage
                    .plugins()
                    .and_then(|p| p.info(name))
                    .map(|info| info.dependencies.clone())
                    .unwrap_or_default()
            })
        } else if entity_type == entity_types::ITEM {
            order_media_items_first(pool, entities).await
        } else {
            entities.iter().collect()
        };

        // A link of an item may name an item a later file holds.
        let coming: Vec<Uuid> = if entity_type == entity_types::ITEM {
            ordered
                .iter()
                .filter_map(|pe| pe.entity.id().parse().ok())
                .collect()
        } else {
            Vec::new()
        };
        storage.expect_items(&coming);

        // The menu links of a set are saved together: only the tree they leave
        // has to be one, not each step on the way to it.
        let mut menu_links = Vec::new();
        if entity_type == entity_types::MENU_LINK {
            storage.expect_items(&set_links);
            let links: Vec<&MenuLink> = ordered.iter().filter_map(|pe| menu_link_of(pe)).collect();
            match storage.save_menu_links(&links).await {
                Ok(saved) => menu_links = saved,
                Err(e) => {
                    for pe in &ordered {
                        failures.push(ConfigImportFailure {
                            filename: pe.filename.clone(),
                            error: format!("failed to save: {e:#}"),
                        });
                    }
                    continue;
                }
            }
        }

        let mut count = 0usize;
        let mut saved_items = Vec::new();
        // Answered in the order of `ordered`, which holds menu links alone then.
        let mut menu_links = menu_links.into_iter();

        for pe in ordered {
            // A tag's tap runs once the import has written it and its parents
            // (below): insert for a tag that was not there before.
            let tag_before = if entity_type == entity_types::TAG
                && crate::gather::term_taps::wanted()
            {
                match pe.entity.id().parse::<Uuid>() {
                    // A failed read cannot say the tag is new: it is
                    // announced as changed, never as a false insert.
                    Ok(id) => Some((
                        id,
                        Tag::find_by_id(pool, id).await.map_or_else(
                            |e| {
                                tracing::warn!(tag = %id, error = %e, "failed to read a tag before importing it");
                                true
                            },
                            |found| found.is_some(),
                        ),
                    )),
                    Err(_) => None,
                }
            } else {
                None
            };
            let result = match menu_links.next() {
                Some(result) => result,
                None => storage.save(&pe.entity).await,
            };
            // With the category, so that the tags of the set are made of the type.
            let result = match (&pe.category_tag_type, result) {
                (Some(tag_type), Ok(())) => {
                    crate::content::tag_kind::set_tag_type(pool, &pe.entity.id(), tag_type).await
                }
                (_, result) => result,
            };
            if let Err(e) = result {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!("failed to save: {e:#}"),
                });
                continue;
            }
            count += 1;
            if let Some(tag) = tag_before {
                saved_tags.push(tag);
            }
            if entity_type == entity_types::ITEM
                && let Ok(id) = pe.entity.id().parse::<Uuid>()
            {
                saved_items.push(id);
            }

            if let Some(permissions) = pe.role_permissions.as_ref() {
                match pe.entity.id().parse::<Uuid>() {
                    Ok(role_id) => {
                        role_grants.push((pe.filename.clone(), role_id, permissions.clone()));
                    }
                    Err(e) => {
                        failures.push(ConfigImportFailure {
                            filename: pe.filename.clone(),
                            error: format!("role ID is not a valid UUID: {e}"),
                        });
                    }
                }
            }

            if let Some(fields) = &pe.tag_fields
                && let Ok(tag_id) = pe.entity.id().parse::<Uuid>()
            {
                tag_fields.push((pe.filename.clone(), tag_id, fields.clone()));
            }
            if !pe.tag_parents.is_empty() {
                match pe.entity.id().parse::<Uuid>() {
                    Ok(tag_id) => {
                        tag_parents.push((pe.filename.clone(), tag_id, pe.tag_parents.clone()));
                    }
                    Err(e) => {
                        failures.push(ConfigImportFailure {
                            filename: pe.filename.clone(),
                            error: format!("tag ID is not a valid UUID: {e}"),
                        });
                    }
                }
            }
        }

        result.warnings.extend(storage.take_warnings());

        // One that was not stored after all leaves no link to it behind.
        let missing = storage.missing_links(&coming).await;
        storage.forget_items(&coming);
        match missing {
            Ok(missing) => drop_missing_links(storage, entities, missing, &mut failures).await,
            Err(e) => failures.push(ConfigImportFailure {
                filename: "(item links)".to_string(),
                error: format!("failed to look up the items links name: {e:#}"),
            }),
        }

        // An item file may name an item a later file holds: with the group
        // saved, the items' references are written again.
        if let Err(e) = crate::content::references::refresh(pool, &saved_items).await {
            failures.push(ConfigImportFailure {
                filename: "(item references)".to_string(),
                error: format!("{e:#}"),
            });
        }

        if count > 0 {
            debug!(entity_type, count, "Imported entity type");
            let counted = if entity_type == THEME_IMAGE_VARIABLES {
                entity_types::VARIABLE
            } else {
                entity_type
            };
            *result.counts.entry(counted.to_string()).or_default() += count;
        }
    }

    // Apply role permissions. Replace semantics, so the file is authoritative:
    // a permission it does not name is revoked. A file that omits the key entirely
    // is not in this list at all and leaves the role's grants untouched.
    for (filename, role_id, permissions) in &role_grants {
        let applied = match pool.acquire().await {
            Ok(mut conn) => Role::set_permissions(&mut conn, *role_id, permissions).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = applied {
            failures.push(ConfigImportFailure {
                filename: filename.clone(),
                error: format!("failed to set permissions for role {role_id}: {e:#}"),
            });
        }
    }

    // Restore tag hierarchy. Parents were resolved in phase 2, so anything that
    // fails here is a storage failure rather than a bad reference.
    for (filename, tag_id, parent_ids) in &tag_parents {
        if let Err(e) = Tag::set_parents(pool, *tag_id, parent_ids).await {
            failures.push(ConfigImportFailure {
                filename: filename.clone(),
                error: format!("failed to set parents for tag {tag_id}: {e:#}"),
            });
        }
    }

    // The fields a tag's type added, where its file names them: after every
    // other write of the set, so a reference among them finds its target and
    // the write keeps the references index, as every item write does.
    for (filename, tag_id, fields) in &tag_fields {
        if let Err(e) = Tag::set_extra_fields(pool, *tag_id, fields).await {
            failures.push(ConfigImportFailure {
                filename: filename.clone(),
                error: format!("failed to set the fields of tag {tag_id}: {e:#}"),
            });
        }
    }

    // Every tag and its parents are written: each imported tag's tap, once.
    for (tag_id, existed) in &saved_tags {
        if *existed {
            crate::gather::term_taps::updated_id(pool, *tag_id).await;
        } else {
            crate::gather::term_taps::inserted_id(pool, *tag_id).await;
        }
    }

    if !failures.is_empty() {
        return Err(ConfigImportFailed {
            failures,
            imported: result.counts,
        }
        .into());
    }

    info!(total = result.total(), "Config import complete");

    Ok(result)
}

/// Save the items of `entities` again that have a link of `missing`, without
/// it, and say so for each: a set may name an item a later file holds, and that
/// file may fail.
async fn drop_missing_links(
    storage: &dyn ConfigStorage,
    entities: &[ParsedEntity],
    missing: Vec<(Uuid, crate::content::field_values::LinkTarget)>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let mut links: BTreeMap<Uuid, Vec<crate::content::field_values::LinkTarget>> = BTreeMap::new();
    for (item, link) in missing {
        links.entry(item).or_default().push(link);
    }
    if links.is_empty() {
        return;
    }
    for pe in entities {
        let ConfigEntity::Item(item) = &pe.entity else {
            continue;
        };
        let Some(links) = links.get(&item.id) else {
            continue;
        };
        let mut item = item.clone();
        if let Some(fields) = item.fields.as_object_mut() {
            for link in links {
                link.take_out(fields);
            }
        }
        let why: Vec<String> = links.iter().map(|link| link.refusal().message).collect();
        let why = why.join(" ");
        let error = match storage.save(&ConfigEntity::Item(item)).await {
            Ok(()) => format!("saved without a link: {why}"),
            Err(e) => format!("{why} The link could not be taken out: {e:#}"),
        };
        failures.push(ConfigImportFailure {
            filename: pe.filename.clone(),
            error,
        });
    }
}

/// Entity types keyed by a UUID that is unique across every site, so a second
/// site loading the same files needs new ids.
const REMAPPED_TYPES: &[&str] = &[
    entity_types::TAG,
    entity_types::URL_ALIAS,
    entity_types::FILE,
    entity_types::ITEM,
    entity_types::TILE,
    entity_types::MENU_LINK,
];

/// Replace, in every file of an import into `site`, each id another site
/// holds with a UUIDv5 of `site` and the old id, so the same files always
/// give the same copy. An id that is free, or already the site's, stays. The
/// table is built from the whole set first and then applied to every
/// reference, so a file naming another file's id is rewritten with it.
async fn remap_ids(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    site: Uuid,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    result: &mut ConfigOpResult,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    // A stage's own file says all its tag file does.
    if let Some(tags) = parsed.get_mut(entity_types::TAG) {
        let before = tags.len();
        tags.retain(|pe| pe.entity.as_tag().is_none_or(|t| t.category_id != "stages"));
        result.skipped += before - tags.len();
    }
    let mut table = HashMap::new();
    for entity_type in REMAPPED_TYPES {
        let Some(entities) = parsed.get(*entity_type) else {
            continue;
        };
        let keys: Vec<String> = entities.iter().map(|pe| pe.entity.id()).collect();
        let held = super::site::holders(storage, pool, entity_type, site, &keys).await?;
        let ids: Vec<(Uuid, Uuid)> = keys
            .iter()
            .filter_map(|key| key.parse::<Uuid>().ok())
            .map(|old| (old, Uuid::new_v5(&site, old.as_bytes())))
            .collect();
        let derived: Vec<String> = ids.iter().map(|(_, new)| new.to_string()).collect();
        let copies = super::site::holders(storage, pool, entity_type, site, &derived).await?;
        for (old, new) in ids {
            // The site's own copy of an id stays the copy even after the other
            // site drops the original, so a rerun finds its rows.
            if held.other_site.contains(&old.to_string()) || copies.own.contains(&new.to_string()) {
                table.insert(old, new);
                *result.remapped.entry(entity_type.to_string()).or_default() += 1;
            }
        }
    }
    let stages = stages_as_the_sites_own(pool, site, parsed).await?;
    for pe in parsed.get(entity_types::STAGE).into_iter().flatten() {
        if let ConfigEntity::Stage(stage) = &pe.entity
            && stages.contains_key(&stage.id)
        {
            *result
                .remapped
                .entry(entity_types::STAGE.to_string())
                .or_default() += 1;
        }
    }
    table.extend(stages);
    if !table.is_empty() {
        for pe in parsed.values_mut().flatten() {
            if let Err(e) = rewrite_ids(pe, &table) {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!(
                        "{e}, and an import into a site never leaves one naming another site's row"
                    ),
                });
            }
        }
    }
    refuse_other_sites_items(storage, pool, site, parsed, failures).await?;
    Ok(())
}

/// The stage a config entity is on, for the kinds that name one.
fn stage_named_by(entity: &mut ConfigEntity) -> Option<&mut Uuid> {
    match entity {
        ConfigEntity::UrlAlias(alias) => Some(&mut alias.stage_id),
        ConfigEntity::MenuLink(link) => Some(&mut link.stage_id),
        ConfigEntity::Tile(tile) => Some(&mut tile.stage_id),
        _ => None,
    }
}

/// Which stage of `site` each stage a set holds or names is, where that is another id: the
/// stage the site has of the file's name, or the copy it has of the one named (the
/// upgrade's, or an earlier import's), or a new one of its own. Live is every site's, and a
/// stage of the site's stays what it is.
async fn stages_as_the_sites_own(
    pool: &PgPool,
    site: Uuid,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
) -> Result<HashMap<Uuid, Uuid>> {
    let mut names: HashMap<Uuid, Option<String>> = HashMap::new();
    for pe in parsed.values_mut().flatten() {
        if let ConfigEntity::Stage(stage) = &pe.entity {
            names.insert(stage.id, Some(stage.machine_name.clone()));
        } else if let Some(stage) = stage_named_by(&mut pe.entity) {
            names.entry(*stage).or_default();
        }
    }
    names.remove(&crate::models::stage::LIVE_STAGE_ID);
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<Uuid> = names.keys().copied().collect();
    let derived: Vec<Uuid> = ids
        .iter()
        .map(|id| Uuid::new_v5(&site, id.as_bytes()))
        .collect();
    // Who has each id, and what the site has for it.
    let held: HashMap<Uuid, Uuid> =
        sqlx::query_as("SELECT id, tenant_id FROM category_tag_rows WHERE id = ANY($1)")
            .bind([ids.as_slice(), derived.as_slice()].concat())
            .fetch_all(pool)
            .await
            .context("failed to read which sites hold the stages of the set")?
            .into_iter()
            .collect();
    let own: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT tag_id, local_name::text, copied_from FROM site_stage WHERE tenant_id = $1",
    )
    .bind(site)
    .fetch_all(pool)
    .await
    .context("failed to read the site's stages")?;
    let mut table = HashMap::new();
    for (id, name) in names {
        if held.get(&id) == Some(&site) {
            continue;
        }
        let copy = Uuid::new_v5(&site, id.as_bytes());
        let here = own
            .iter()
            .find(|(_, local, _)| name.as_ref() == Some(local))
            .or_else(|| own.iter().find(|(tag, _, _)| *tag == copy))
            .or_else(|| own.iter().find(|(_, _, from)| *from == Some(id)))
            .map(|(tag, _, _)| *tag);
        if let Some(here) = here {
            table.insert(id, here);
        } else if name.is_some() && held.contains_key(&id) {
            table.insert(id, copy);
        }
    }
    Ok(table)
}

/// Fail each file that puts a row in a stage of another site than the row's own, or, on a
/// site's own import, in one that is neither stored nor in the set: the database refuses
/// the row, with part of the set written.
///
/// A row is of the site the set is imported into, but one that is stored stays where it is:
/// the main site's import may hold other sites' rows, as an export of every site's has them.
/// Such a row in a stage of the main site's goes to the copy its site has of it.
async fn refuse_stages_of_other_sites(
    pool: &PgPool,
    site: Option<Uuid>,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    let arriving: HashSet<Uuid> = parsed
        .get(entity_types::STAGE)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Stage(stage) => Some(stage.id),
            _ => None,
        })
        .collect();
    let mut named: Vec<(&str, Uuid, &mut Uuid)> = Vec::new();
    for pe in parsed.values_mut().flatten() {
        let row = match &pe.entity {
            ConfigEntity::UrlAlias(alias) => alias.id,
            ConfigEntity::MenuLink(link) => link.id,
            ConfigEntity::Tile(tile) => tile.id,
            _ => continue,
        };
        if let Some(stage) = stage_named_by(&mut pe.entity)
            && *stage != crate::models::stage::LIVE_STAGE_ID
        {
            named.push((&pe.filename, row, stage));
        }
    }
    if named.is_empty() {
        return Ok(());
    }
    let into = site.unwrap_or(DEFAULT_TENANT_ID);
    let rows: Vec<Uuid> = named.iter().map(|(_, row, _)| *row).collect();
    let site_of: HashMap<Uuid, Uuid> = sqlx::query_as(
        "SELECT id, tenant_id FROM url_alias WHERE id = ANY($1) \
         UNION ALL SELECT id, tenant_id FROM item WHERE id = ANY($1)",
    )
    .bind(&rows)
    .fetch_all(pool)
    .await
    .context("failed to read which sites the rows of the set are of")?
    .into_iter()
    .collect();
    let ids: Vec<Uuid> = named.iter().map(|(_, _, stage)| **stage).collect();
    let copies: HashMap<(Uuid, Uuid), Uuid> = sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
        "SELECT tenant_id, copied_from, tag_id FROM site_stage WHERE copied_from = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    .context("failed to read the sites' copies of the stages the set names")?
    .into_iter()
    .map(|(site, from, copy)| ((site, from), copy))
    .collect();
    let held: HashMap<Uuid, Uuid> =
        sqlx::query_as("SELECT id, tenant_id FROM category_tag_rows WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(pool)
            .await
            .context("failed to read which sites hold the stages the set names")?
            .into_iter()
            .collect();
    for (filename, row, named) in named {
        let stage = *named;
        let of = site_of.get(&row).copied().unwrap_or(into);
        let open = match held.get(&stage) {
            Some(holder) if *holder == of => true,
            _ if of != into => match copies.get(&(of, stage)) {
                Some(copy) => {
                    *named = *copy;
                    true
                }
                None => false,
            },
            Some(_) => false,
            None => site.is_none() || arriving.contains(&stage),
        };
        if !open {
            failures.push(ConfigImportFailure {
                filename: filename.to_string(),
                error: format!("it is in the stage {stage}, which the site does not have"),
            });
        }
    }
    Ok(())
}

/// Read a set from before the standard menus had tiles as one written now
/// (`services::standard_menus`), which is told by its holding no menu record:
/// the `user` menu is the `account` menu, in its links, in the tiles that name
/// it and in what a content type offers, unless the set or the site (for a set
/// of a whole network, any site of it) has a `user` menu to keep; and the tile the main menu
/// was drawn by, still where it was made, is the navigation bar.
async fn name_menus_as_now(
    pool: &PgPool,
    site: Option<Uuid>,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
) -> Result<()> {
    use crate::services::standard_menus::{OLD_ACCOUNT, display_of, menu_of};
    if parsed
        .get(entity_types::MENU)
        .is_some_and(|menus| !menus.is_empty())
    {
        return Ok(());
    }
    let named = |name: &str| {
        parsed.values().flatten().any(|pe| match &pe.entity {
            ConfigEntity::MenuLink(link) => link.menu_name == name,
            ConfigEntity::Tile(tile) => tile.tile_type == "menu" && menu_of(&tile.config) == name,
            _ => false,
        })
    };
    let rename = named(OLD_ACCOUNT)
        && !named("account")
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM menu \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) AND name = $2)",
        )
        .bind(site)
        .bind(OLD_ACCOUNT)
        .fetch_one(pool)
        .await
        .context("failed to look for the menu named user")?;
    for pe in parsed.values_mut().flatten() {
        match &mut pe.entity {
            ConfigEntity::MenuLink(link) if rename && link.menu_name == OLD_ACCOUNT => {
                link.menu_name = "account".to_string();
            }
            ConfigEntity::ItemType(kind) if rename => {
                if let Some(menus) = kind
                    .settings
                    .get_mut("menus")
                    .and_then(|m| m.as_array_mut())
                    && menus.iter().any(|menu| menu == OLD_ACCOUNT)
                {
                    menus.retain(|menu| menu != OLD_ACCOUNT && menu != "account");
                    menus.push("account".into());
                }
            }
            ConfigEntity::Tile(tile) if tile.tile_type == "menu" => {
                let menu = menu_of(&tile.config).to_string();
                let Some(config) = tile.config.as_object() else {
                    continue;
                };
                let mut config = config.clone();
                if rename && menu == OLD_ACCOUNT {
                    config.insert("menu_name".to_string(), "account".into());
                } else if menu == "main"
                    && tile.machine_name == "main_menu"
                    && tile.region == "navigation"
                    && display_of(&tile.config).is_empty()
                {
                    config.insert("display".to_string(), "main_nav".into());
                }
                tile.config = config.into();
            }
            _ => {}
        }
    }
    Ok(())
}

/// Fail each file whose `/item/<id>` path, after the rewrite, still names an
/// item another site holds because the set carries no file for it: such a
/// reference has no copy to follow, and saving it would point this site at
/// another site's row.
async fn refuse_other_sites_items(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    site: Uuid,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    let mut named: Vec<(&str, String)> = Vec::new();
    for pe in parsed.values().flatten() {
        let path = match &pe.entity {
            ConfigEntity::UrlAlias(a) => Some(a.source.as_str()),
            ConfigEntity::MenuLink(l) => Some(l.path.as_str()),
            ConfigEntity::Variable { value, .. } => value.as_str(),
            _ => None,
        };
        if let Some(id) = path.and_then(|p| p.strip_prefix("/item/")) {
            named.push((pe.filename.as_str(), id.to_string()));
        }
    }
    if named.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = named.iter().map(|(_, id)| id.clone()).collect();
    let held = super::site::holders(storage, pool, entity_types::ITEM, site, &keys).await?;
    for (filename, id) in named {
        if held.other_site.contains(&id) {
            failures.push(ConfigImportFailure {
                filename: filename.to_string(),
                error: format!(
                    "names item {id}, which another site holds and the files do not carry"
                ),
            });
        }
    }
    Ok(())
}

// The 32 digit form, which a record reference also parses.
// A fixed pattern, valid as written.
#[allow(clippy::expect_used)]
static COMPACT_UUID_TEXT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)\b[0-9a-f]{32}\b").expect("a fixed pattern")
});

// A fixed pattern, valid as written.
#[allow(clippy::expect_used)]
static UUID_TEXT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new("(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("a fixed pattern")
});

/// `table`'s new id for `id`, when it has one.
fn swap_id(id: &mut Uuid, table: &HashMap<Uuid, Uuid>) {
    if let Some(new) = table.get(id) {
        *id = *new;
    }
}

/// Every id of `table` inside the string values of `value` (an item field, a
/// path, a body linking `/item/<id>`), replaced. An object key naming one
/// cannot be rewritten without guessing what reads it, so it is refused.
fn rewrite_json(
    value: &mut serde_json::Value,
    table: &HashMap<Uuid, Uuid>,
) -> std::result::Result<(), String> {
    match value {
        serde_json::Value::String(s) => rewrite_text(s, table),
        serde_json::Value::Array(values) => {
            for v in values {
                rewrite_json(v, table)?;
            }
        }
        serde_json::Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                let named = UUID_TEXT.find_iter(key).any(|m| {
                    m.as_str()
                        .parse::<Uuid>()
                        .is_ok_and(|id| table.contains_key(&id))
                });
                if named {
                    return Err(format!("the key '{key}' names an id that is remapped"));
                }
                rewrite_json(v, table)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn rewrite_text(text: &mut String, table: &HashMap<Uuid, Uuid>) {
    let compact = COMPACT_UUID_TEXT.replace_all(text, |caps: &regex::Captures<'_>| {
        match caps[0].parse::<Uuid>().ok().and_then(|id| table.get(&id)) {
            Some(new) => new.simple().to_string(),
            None => caps[0].to_string(),
        }
    });
    if let std::borrow::Cow::Owned(new) = compact {
        *text = new;
    }
    let swapped = UUID_TEXT.replace_all(text, |caps: &regex::Captures<'_>| {
        match caps[0].parse::<Uuid>().ok().and_then(|id| table.get(&id)) {
            Some(new) => new.to_string(),
            None => caps[0].to_string(),
        }
    });
    if let std::borrow::Cow::Owned(new) = swapped {
        *text = new;
    }
}

/// Point every id `pe` holds or names at its new one.
fn rewrite_ids(
    pe: &mut ParsedEntity,
    table: &HashMap<Uuid, Uuid>,
) -> std::result::Result<(), String> {
    for parent in &mut pe.tag_parents {
        swap_id(parent, table);
    }
    if let Some(stage) = stage_named_by(&mut pe.entity) {
        swap_id(stage, table);
    }
    // A tag's added fields name items and files as an item's fields do.
    for value in pe
        .tag_fields
        .iter_mut()
        .flat_map(|fields| fields.values_mut())
    {
        rewrite_json(value, table)?;
    }
    match &mut pe.entity {
        ConfigEntity::Item(item) => {
            swap_id(&mut item.id, table);
            rewrite_json(&mut item.fields, table)?;
        }
        ConfigEntity::ItemTranslation(t) => {
            swap_id(&mut t.item_id, table);
            rewrite_json(&mut t.fields, table)?;
        }
        ConfigEntity::UrlAlias(a) => {
            swap_id(&mut a.id, table);
            rewrite_text(&mut a.source, table);
        }
        ConfigEntity::MenuLink(l) => {
            swap_id(&mut l.id, table);
            l.parent_id.iter_mut().for_each(|p| swap_id(p, table));
            rewrite_text(&mut l.path, table);
        }
        ConfigEntity::Tile(t) => {
            swap_id(&mut t.id, table);
            rewrite_json(&mut t.config, table)?;
            rewrite_json(&mut t.visibility, table)?;
        }
        ConfigEntity::Tag(t) => swap_id(&mut t.id, table),
        ConfigEntity::Stage(s) => swap_id(&mut s.id, table),
        ConfigEntity::File(f) => swap_id(&mut f.id, table),
        ConfigEntity::Variable { value, .. } => rewrite_json(value, table)?,
        ConfigEntity::PluginRow(row) => {
            for value in row.row.values_mut() {
                rewrite_json(value, table)?;
            }
        }
        ConfigEntity::GatherQuery(query) => {
            let mut definition =
                serde_json::to_value(&query.definition).map_err(|e| e.to_string())?;
            let mut display = serde_json::to_value(&query.display).map_err(|e| e.to_string())?;
            rewrite_json(&mut definition, table)?;
            rewrite_json(&mut display, table)?;
            query.definition = serde_json::from_value(definition).map_err(|e| e.to_string())?;
            query.display = serde_json::from_value(display).map_err(|e| e.to_string())?;
        }
        _ => {}
    }
    Ok(())
}

/// Keep, of an import into `site`, what a site holds: a variable no site
/// holds, or a row of a plugin table that names no site, is skipped with a
/// warning naming it; a plugin row takes the site, and is known by the key it
/// is written under (its body's, whatever its file is named); and a file
/// whose id another site or the network holds fails, so nothing at all is
/// written. (Network only types never got this far: see
/// [`read_and_validate_files_within`].)
async fn narrow_to_site(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    site: Uuid,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    result: &mut ConfigOpResult,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    // Read only when the set holds a plugin's variable.
    let runs = if parsed.get(entity_types::VARIABLE).is_some_and(|vars| {
        vars.iter().any(|pe| {
            matches!(&pe.entity, ConfigEntity::Variable { key, .. } if key.starts_with("plugin."))
        })
    }) {
        super::site::plugins_run_by(pool, site).await?
    } else {
        HashSet::new()
    };
    for (entity_type, entities) in parsed.iter_mut() {
        let shape = if storage
            .plugins()
            .is_some_and(|p| p.owner(entity_type).is_some())
        {
            plugin_config::table_shape(pool, entity_type).await?
        } else {
            None
        };
        let type_reason = shape
            .as_ref()
            .filter(|shape| !shape.columns.iter().any(|c| c == "tenant_id"))
            .map(|_| "this plugin table names no site, so its rows are the network's");
        let mut kept = Vec::new();
        let mut lives = Vec::new();
        for mut pe in std::mem::take(entities) {
            let reason = type_reason.map(str::to_string).or(match &pe.entity {
                ConfigEntity::Variable { key, .. } => super::site::variable_not_per_site(
                    key,
                    &runs,
                    super::is_secret_variable_key(storage, key),
                ),
                _ => None,
            });
            if let Some(reason) = reason {
                result
                    .warnings
                    .push(format!("skipped {}: {reason}", pe.filename));
                result.skipped += 1;
                continue;
            }
            // The site has the row, as every site does, and may not change it.
            if let ConfigEntity::Category(category) = &pe.entity
                && crate::models::CategoryRefused::if_stages_of_a_site(&category.id).is_err()
            {
                let stored = storage.load(entity_type, &category.id).await?;
                if !same_as_stored(pool, stored.as_ref(), &pe).await? {
                    result.warnings.push(format!(
                        "skipped {}: the category 'stages' holds the workflow stages and stays \
                         as the site has it",
                        pe.filename
                    ));
                    result.skipped += 1;
                    continue;
                }
            }
            // Live is every site's: of its file a site takes whether its new content
            // lands there, and nothing else.
            if let ConfigEntity::Stage(stage) = &mut pe.entity
                && stage.id == crate::models::stage::LIVE_STAGE_ID
            {
                let live = Stage::find_by_id(pool, stage.id).await?;
                match live {
                    Some(live) if stage.is_default && !live.is_default => {
                        *stage = Stage {
                            is_default: true,
                            ..live
                        };
                        lives.push(pe);
                    }
                    _ => result.skipped += 1,
                }
                continue;
            }
            if let (ConfigEntity::PluginRow(row), Some(shape)) = (&mut pe.entity, &shape) {
                row.row
                    .insert("tenant_id".to_string(), site.to_string().into());
                row.id = plugin_config::row_id(shape, &row.row);
            }
            kept.push(pe);
        }
        if !kept.is_empty() {
            let keys: Vec<String> = kept.iter().map(|pe| pe.entity.id()).collect();
            let held = super::site::holders(storage, pool, entity_type, site, &keys).await?;
            let keys: HashSet<String> = keys.into_iter().collect();
            let refuse = |pe: &ParsedEntity, why: String| ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!("{why}, and an import into a site never writes there"),
            };
            let mut admitted = Vec::new();
            for pe in kept {
                let id = pe.entity.id();
                let stored = if held.network.contains(&id) {
                    storage.load(entity_type, &id).await?
                } else {
                    None
                };
                if held.other_site.contains(&id)
                    || (held.network.contains(&id)
                        && !same_as_stored(pool, stored.as_ref(), &pe).await?)
                {
                    failures.push(refuse(
                        &pe,
                        format!("{entity_type} '{id}' is stored on another site or the network"),
                    ));
                } else if held.network.contains(&id) {
                    // What every site inherits, as the file says it (a built
                    // in text format): the site has it.
                    result.warnings.push(format!(
                        "skipped {}: the network holds it as the file says, and the site \
                         inherits it",
                        pe.filename
                    ));
                    result.skipped += 1;
                    continue;
                }
                admitted.push(pe);
            }
            kept = admitted;
            for pe in &kept {
                if let ConfigEntity::TextFormat(format) = &pe.entity
                    && let Err(e) = text_format_problem(format)
                {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!("{e:#}"),
                    });
                }
            }

            // A row named from outside the set is one of the site's own: a
            // menu link's parent.
            if entity_type == entity_types::MENU_LINK {
                let parents: Vec<String> = kept
                    .iter()
                    .filter_map(|pe| menu_link_of(pe)?.parent_id.map(|p| p.to_string()))
                    .collect();
                let held = super::site::holders(storage, pool, entity_type, site, &parents).await?;
                for pe in &kept {
                    if let Some(parent) = menu_link_of(pe).and_then(|l| l.parent_id)
                        && !keys.contains(&parent.to_string())
                        && (held.network.contains(&parent.to_string())
                            || held.other_site.contains(&parent.to_string()))
                    {
                        failures.push(refuse(
                            pe,
                            format!(
                                "its parent menu link {parent} is another site's or the network's"
                            ),
                        ));
                    }
                }
            }
        }
        kept.extend(lives);
        *entities = kept;
    }
    Ok(())
}

/// The admin form's rules for a text format, as the current scope applies
/// them. A built-in format's filter is checked against what it ships with.
fn text_format_problem(format: &crate::content::text_format::TextFormat) -> Result<()> {
    let shipped = crate::content::text_format::built_in()
        .into_iter()
        .find(|f| f.format == format.format);
    let problems = crate::content::text_format::validate(format, shipped.as_ref());
    if let Some((_, message)) = problems.first() {
        anyhow::bail!("invalid text format {}: {message}", format.format);
    }
    Ok(())
}

/// Leave out of an import every entity already stored as its file says, so
/// that importing a site's own export, or the same set again, reports no
/// change.
async fn drop_unchanged(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    result: &mut ConfigOpResult,
) -> Result<()> {
    for (entity_type, entities) in parsed.iter_mut() {
        // Loading one row of a plugin's table reads the whole table, so a set
        // of many rows reads it once here instead of once for each.
        let plugin_table = storage
            .plugins()
            .is_some_and(|p| p.owner(entity_type).is_some());
        let mut table: Option<HashMap<String, ConfigEntity>> = None;
        if plugin_table && !entities.is_empty() {
            let rows = storage.list(entity_type, None).await?;
            table = Some(rows.into_iter().map(|row| (row.id(), row)).collect());
        }
        let mut kept = Vec::new();
        for pe in std::mem::take(entities) {
            let stored = match &mut table {
                Some(rows) => rows.remove(&pe.entity.id()),
                None => storage.load(entity_type, &pe.entity.id()).await?,
            };
            if same_as_stored(pool, stored.as_ref(), &pe).await? {
                result.unchanged += 1;
            } else {
                kept.push(pe);
            }
        }
        *entities = kept;
    }
    Ok(())
}

/// Whether `stored`, what the current scope sees under the id of `pe`, is
/// exactly as its file says. Compared as an export writes them, which leaves
/// out what the store keeps for itself (a gather's timestamps).
async fn same_as_stored(
    pool: &PgPool,
    stored: Option<&ConfigEntity>,
    pe: &ParsedEntity,
) -> Result<bool> {
    let Some(stored) = stored else {
        return Ok(false);
    };
    if let (ConfigEntity::Role(stored), ConfigEntity::Role(incoming)) = (stored, &pe.entity)
        && incoming.requires_second_factor.is_none()
    {
        // What a file leaves out is kept, so it is no difference.
        let mut filled = incoming.clone();
        filled.requires_second_factor = stored.requires_second_factor;
        return Ok(entity_yaml(&ConfigEntity::Role(stored.clone()))
            == entity_yaml(&ConfigEntity::Role(filled)));
    }
    if let (ConfigEntity::Tile(stored), ConfigEntity::Tile(incoming)) = (stored, &pe.entity) {
        // A file from before tiles were items may say it in other words.
        let mut conn = pool.acquire().await?;
        return tile_store::stored_as_said(&mut conn, incoming, stored).await;
    }
    let written = entity_yaml(stored);
    Ok(written.is_some()
        && written == entity_yaml(&pe.entity)
        && same_bytes(stored, &pe.entity)
        && same_parents(pool, pe).await?
        && same_fields(pool, pe).await?
        && same_tag_type(pool, pe).await?)
}

/// An entity as its export file holds it (a tag without its parents, which
/// [`same_parents`] compares, and without its timestamps, which the store sets
/// itself on insert).
fn entity_yaml(entity: &ConfigEntity) -> Option<String> {
    let mut ignored = Vec::new();
    match entity {
        ConfigEntity::Tag(tag) => serialize_tag_entity(
            &Tag {
                created: 0,
                changed: 0,
                ..tag.clone()
            },
            Vec::new(),
            None,
            &mut ignored,
        ),
        // Where an export put the bytes (two files of one name take two
        // paths) is not stored; the bytes are compared by `same_bytes`. The
        // storage URI and public path are kept for a new file only (S16): a
        // stored file keeps its own, so neither is a change.
        ConfigEntity::File(file) => serialize_entity(
            &ConfigEntity::File(super::ConfigFile {
                path: String::new(),
                uri: None,
                public_path: None,
                ..file.clone()
            }),
            &mut ignored,
        ),
        other => serialize_entity(other, &mut ignored),
    }
}

/// Whether a file's stored bytes are the set's.
fn same_bytes(stored: &ConfigEntity, incoming: &ConfigEntity) -> bool {
    match (stored, incoming) {
        (ConfigEntity::File(a), ConfigEntity::File(b)) => a.data == b.data,
        _ => true,
    }
}

/// Whether a category's stored tag type is the one its file names (a file naming
/// none leaves it as it is).
async fn same_tag_type(pool: &PgPool, pe: &ParsedEntity) -> Result<bool> {
    let Some(declared) = &pe.category_tag_type else {
        return Ok(true);
    };
    let id = pe.entity.id();
    let stored = tag_types_of(pool, std::slice::from_ref(&id)).await?;
    Ok(stored.get(&id).is_some_and(|(name, _)| name == declared))
}

/// Whether a tag's stored fields beyond its own are the ones its file names
/// (a file naming none leaves them as they are).
async fn same_fields(pool: &PgPool, pe: &ParsedEntity) -> Result<bool> {
    let (ConfigEntity::Tag(tag), Some(declared)) = (&pe.entity, &pe.tag_fields) else {
        return Ok(true);
    };
    let stored = Tag::extra_fields(pool, &[tag.id])
        .await?
        .remove(&tag.id)
        .unwrap_or_default();
    Ok(&stored == declared)
}

/// Whether a tag's stored parents are the ones its file names (a file naming
/// none leaves them as they are).
async fn same_parents(pool: &PgPool, pe: &ParsedEntity) -> Result<bool> {
    let ConfigEntity::Tag(tag) = &pe.entity else {
        return Ok(true);
    };
    if pe.tag_parents.is_empty() {
        return Ok(true);
    }
    let mut stored: Vec<Uuid> = Tag::get_parents(pool, tag.id)
        .await?
        .into_iter()
        .map(|t| t.id)
        .collect();
    let mut declared = pe.tag_parents.clone();
    stored.sort();
    declared.sort();
    Ok(stored == declared)
}

/// Of `entities`, the ones an export of `site` writes: its own rows, never a
/// network only type, nor a row the site only inherits from the network.
async fn site_rows(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    site: Uuid,
    entity_type: &str,
    entities: Vec<ConfigEntity>,
    warnings: &mut Vec<String>,
) -> Result<Vec<ConfigEntity>> {
    let plugin_table = storage
        .plugins()
        .is_some_and(|p| p.owner(entity_type).is_some());
    if super::site::network_only(entity_type).is_some()
        || (plugin_table && !super::site::plugin_table_is_per_site(pool, entity_type).await?)
    {
        return Ok(Vec::new());
    }
    // The category of the workflow stages is no site's to change, and a stage's own file
    // says all its tag would.
    let entities: Vec<ConfigEntity> = entities
        .into_iter()
        .filter(|entity| entity.as_category().is_none_or(|c| c.id != "stages"))
        .filter(|entity| entity.as_tag().is_none_or(|t| t.category_id != "stages"))
        .collect();
    // A site's variables are read from its own settings already.
    if entity_type == entity_types::VARIABLE {
        let runs = super::site::plugins_run_by(pool, site).await?;
        return Ok(entities
            .into_iter()
            .filter(|entity| {
                let ConfigEntity::Variable { key, .. } = entity else {
                    return true;
                };
                // The site's own record of the tiles it was given, which every
                // site has, and of what the upgrade found: nothing an operator could act on.
                if key == crate::theme::default_tiles::PLACED_KEY
                    || key == crate::services::standard_menus::APART_KEY
                {
                    return false;
                }
                let reason = super::site::variable_not_per_site(
                    key,
                    &runs,
                    super::is_secret_variable_key(storage, key),
                );
                if let Some(reason) = &reason
                    && !RUNTIME_STATE_KEYS.contains(&key.as_str())
                {
                    warnings.push(format!("not exported: variable '{key}': {reason}"));
                }
                reason.is_none()
            })
            .collect());
    }
    let keys: Vec<String> = entities.iter().map(ConfigEntity::id).collect();
    let held = super::site::holders(storage, pool, entity_type, site, &keys).await?;
    Ok(entities
        .into_iter()
        .filter(|entity| held.own.contains(&entity.id()))
        .collect())
}

/// Of `entities`, the ones an export of no named site writes: the main site's rows
/// and the network's, never one another site holds. What they refer to is among
/// them, so that a fresh install takes the set.
async fn of_the_main_site(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    entity_type: &str,
    entities: Vec<ConfigEntity>,
) -> Result<Vec<ConfigEntity>> {
    if entities.is_empty() || super::site::network_only(entity_type).is_some() {
        return Ok(entities);
    }
    let keys: Vec<String> = entities.iter().map(ConfigEntity::id).collect();
    let held = super::site::holders(storage, pool, entity_type, DEFAULT_TENANT_ID, &keys).await?;
    Ok(entities
        .into_iter()
        .filter(|entity| !held.other_site.contains(&entity.id()))
        .collect())
}

/// One line for each site but the main one, with the command that exports it: every
/// site has content, its categories at least, and `dir` holds none of it.
async fn exports_of_other_sites(pool: &PgPool, dir: &Path) -> Result<Vec<String>> {
    let sites: Vec<String> =
        sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id <> $1 ORDER BY machine_name")
            .bind(DEFAULT_TENANT_ID)
            .fetch_all(pool)
            .await
            .context("failed to list the other sites")?;
    let folder = dir
        .file_name()
        .map_or_else(|| "config".into(), |name| name.to_string_lossy());
    Ok(sites
        .into_iter()
        .map(|site| {
            let into = dir.with_file_name(format!("{folder}-{site}"));
            format!(
                "nothing of the site '{site}' is in this export: `trovato config export {} \
                 --site {site}` exports it",
                into.display()
            )
        })
        .collect())
}

/// Take the tags stored on another site than the main one out of a set imported
/// without `--site`, with a warning for each site: they stay as they are, as that
/// site's categories do. A set holds such a tag when it was exported while every
/// site's were in one list. The warning names no command: with `--site` the whole set
/// is refused for the main site's tags, and brings those of every other site along.
async fn leave_other_sites_tags(
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let Some(tags) = parsed.get_mut(entity_types::TAG) else {
        return Ok(());
    };
    let ids: Vec<Uuid> = tags
        .iter()
        .filter_map(|pe| Some(pe.entity.as_tag()?.id))
        .collect();
    let elsewhere: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT tag.id, site.machine_name FROM category_tag_rows tag \
         JOIN tenant site ON site.id = tag.tenant_id \
         WHERE tag.id = ANY($1) AND tag.tenant_id <> $2",
    )
    .bind(&ids)
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to read which sites have the tags of the set")?
    .into_iter()
    .collect();
    let mut left: BTreeMap<&str, usize> = BTreeMap::new();
    tags.retain(|pe| {
        let site = pe.entity.as_tag().and_then(|tag| elsewhere.get(&tag.id));
        if let Some(site) = site {
            *left.entry(site).or_default() += 1;
        }
        site.is_none()
    });
    for (site, count) in left {
        let (tags, stay) = if count == 1 {
            ("tag", "stays as it is")
        } else {
            ("tags", "stay as they are")
        };
        warnings.push(format!(
            "{count} {tags} of the set stored on the site '{site}' {stay}; to change them from \
             files, import a folder that holds only that site's own files into the site"
        ));
    }
    Ok(())
}

/// Take the stages of another site than the main one out of a set imported without
/// `--site`, with a warning for each: a stage never moves to another site.
async fn leave_other_sites_stages(
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let Some(stages) = parsed.get_mut(entity_types::STAGE) else {
        return Ok(());
    };
    let ids: Vec<String> = stages.iter().map(|pe| pe.entity.id()).collect();
    let elsewhere: HashSet<String> = sqlx::query_scalar(
        "SELECT id::text FROM category_tag WHERE id::text = ANY($1) AND tenant_id <> $2",
    )
    .bind(&ids)
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to read which sites have the stages of the set")?
    .into_iter()
    .collect();
    stages.retain(|pe| {
        let left = elsewhere.contains(&pe.entity.id());
        if left {
            warnings.push(format!(
                "left out {}: the stage is another site's, and stays as it is there",
                pe.filename
            ));
        }
        !left
    });
    Ok(())
}

/// Refuse, in a set imported without `--site`, each tag whose parent is stored on
/// another site than the main one, where the tag would be written: a parent is a tag
/// of the same category, and the write would stop on it with half of the set stored.
/// Called once the tags another site has are out of the set
/// ([`leave_other_sites_tags`]).
async fn refuse_parents_of_other_sites(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    let tags = || parsed.get(entity_types::TAG).into_iter().flatten();
    let parents: Vec<Uuid> = tags().flat_map(|pe| pe.tag_parents.clone()).collect();
    if parents.is_empty() {
        return Ok(());
    }
    let elsewhere: HashMap<Uuid, (String, String)> = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT tag.id, tag.label, site.machine_name FROM category_tag_rows tag \
             JOIN tenant site ON site.id = tag.tenant_id \
             WHERE tag.id = ANY($1) AND tag.tenant_id <> $2",
    )
    .bind(&parents)
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to read which sites have the parents of the set's tags")?
    .into_iter()
    .map(|(id, label, site)| (id, (label, site)))
    .collect();
    for pe in tags() {
        let Some(tag) = pe.entity.as_tag() else {
            continue;
        };
        for parent in &pe.tag_parents {
            if let Some((label, site)) = elsewhere.get(parent) {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!(
                        "the tag '{}' ({}) has the parent '{label}' ({parent}), which is a tag \
                         of the site '{site}': the main site cannot have a tag under it; leave \
                         this file out, or take the parent out of it",
                        tag.label, tag.id
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Refuse a gather in the set whose feed path, or derived Atom path, another
/// gather's feed already declares or derives: the check the admin form runs
/// ([`crate::gather::GatherService::feed_path_refusals`]), against the
/// gathers as they will stand once the set is written (the stored ones, each
/// replaced by the set's copy of the same id, and the set's new ones).
///
/// Compared with what the import's site is served alone: its own gathers and the
/// catalogue's. Another site may give a feed of its own the same path.
async fn validate_gather_feeds(
    storage: &dyn ConfigStorage,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let Some(incoming) = parsed.get(entity_types::GATHER_QUERY) else {
        return;
    };
    let every: Vec<(&str, &GatherQuery)> = incoming
        .iter()
        .filter_map(|pe| Some((pe.filename.as_str(), pe.entity.as_gather_query()?)))
        .collect();
    // Only a gather with a feed is checked; every one in the set replaces
    // its stored copy.
    let incoming: Vec<(&str, &GatherQuery)> = every
        .iter()
        .copied()
        .filter(|(_, q)| q.display.feed.is_some())
        .collect();
    if incoming.is_empty() {
        return;
    }
    let stored = match storage.list(entity_types::GATHER_QUERY, None).await {
        Ok(stored) => stored,
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: "(gather queries)".to_string(),
                error: format!("failed to read the stored gathers: {e:#}"),
            });
            return;
        }
    };
    let replaced: HashSet<&str> = every.iter().map(|(_, q)| q.query_id.as_str()).collect();
    let after: Vec<GatherQuery> = stored
        .into_iter()
        .filter_map(ConfigEntity::into_gather_query)
        .filter(|q| !replaced.contains(q.query_id.as_str()))
        .chain(every.iter().map(|(_, q)| (*q).clone()))
        .collect();
    for (filename, query) in &incoming {
        for error in crate::gather::GatherService::feed_path_refusals(
            &query.query_id,
            &query.display,
            &after,
        ) {
            failures.push(ConfigImportFailure {
                filename: (*filename).to_string(),
                error,
            });
        }
    }
}

/// The machine names (what `--site` takes) of `sites`, by id; none read when
/// `sites` is empty. A site missing here is named by its id.
async fn site_machine_names(pool: &PgPool, sites: &[Uuid]) -> HashMap<Uuid, String> {
    if sites.is_empty() {
        return HashMap::new();
    }
    sqlx::query_as::<_, (Uuid, String)>("SELECT id, machine_name FROM tenant WHERE id = ANY($1)")
        .bind(sites)
        .fetch_all(pool)
        .await
        .map(|rows| rows.into_iter().collect())
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "could not read the sites' names for a refusal");
            HashMap::new()
        })
}

/// Refuse, before anything is written, a gather whose filter names a ranked
/// candidate provider the kernel does not register, so a dry run reports it
/// and a real import never applies part of the set.
fn validate_gather_providers(
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    for pe in parsed.get(entity_types::GATHER_QUERY).into_iter().flatten() {
        let Some(query) = pe.entity.as_gather_query() else {
            continue;
        };
        for error in crate::gather::GatherService::ranked_provider_errors(&query.definition) {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            });
        }
    }
}

/// Refuse a record gather whose `fields` names something its record type does
/// not declare, before anything is written. The record types are read from the
/// manifests on disk; without them the check is left to the save.
fn validate_record_gather_fields(
    storage: &dyn ConfigStorage,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let (Some(incoming), Some(plugins)) =
        (parsed.get(entity_types::GATHER_QUERY), storage.plugins())
    else {
        return;
    };
    for pe in incoming {
        let Some(query) = pe.entity.as_gather_query() else {
            continue;
        };
        for error in
            crate::gather::GatherService::undeclared_record_fields(&query.definition, &|name| {
                plugins.record_type(name)
            })
        {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            });
        }
    }
}

/// Fail each tag file whose slug another tag of the category has when the file's
/// turn comes, which the database would refuse with a part of the set written:
/// two files of the set with one slug, or a stored tag that has it and no
/// earlier file gives it another. Reads only.
async fn validate_tag_slugs(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    // In the order they are saved.
    let tags: Vec<(&ParsedEntity, &Tag)> = parsed
        .get(entity_types::TAG)
        .into_iter()
        .flatten()
        .filter_map(|pe| Some((pe, pe.entity.as_tag()?)))
        .filter(|(_, tag)| tag.category_id != "stages")
        .collect();
    if tags.is_empty() {
        return Ok(());
    }
    type StoredTag = (Uuid, Uuid, String, Option<String>);
    let ids: Vec<Uuid> = tags.iter().map(|(_, tag)| tag.id).collect();
    let mut rows: Vec<StoredTag> = sqlx::query_as(
        "SELECT id, tenant_id, category_id, slug::text FROM category_tag_rows \
         WHERE id = ANY($1) AND category_id <> 'stages'",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    .context("failed to read the stored tags of the set")?;
    let stored: HashMap<Uuid, (Uuid, String, Option<String>)> = rows
        .iter()
        .map(|(id, tenant, category, slug)| (*id, (*tenant, category.clone(), slug.clone())))
        .collect();
    // A stored tag stays in its category, on its site, whatever its file says.
    let place = |tag: &Tag| match stored.get(&tag.id) {
        Some((tenant, category, _)) => (*tenant, category.clone()),
        None => (crate::tenant_scope::write_tenant(), tag.category_id.clone()),
    };
    let categories: Vec<String> = tags.iter().map(|(_, tag)| place(tag).1).collect();
    let slugs: Vec<String> = tags
        .iter()
        .filter_map(|(_, tag)| tag.slug.clone())
        .collect();
    let holders: Vec<StoredTag> = sqlx::query_as(
        "SELECT id, tenant_id, category_id, slug::text FROM category_tag_rows \
         WHERE category_id = ANY($1) AND slug = ANY($2) AND category_id <> 'stages'",
    )
    .bind(&categories)
    .bind(&slugs)
    .fetch_all(pool)
    .await
    .context("failed to read the slugs of the set")?;
    rows.extend(holders);
    let mut taken: HashMap<(Uuid, String, String), Uuid> = rows
        .into_iter()
        .filter_map(|(id, tenant, category, slug)| Some(((tenant, category, slug?), id)))
        .collect();
    let files: HashMap<Uuid, &str> = tags
        .iter()
        .map(|(pe, tag)| (tag.id, pe.filename.as_str()))
        .collect();
    for (pe, tag) in &tags {
        // A file that names no slug leaves the stored one.
        let Some(slug) = tag.slug.clone().filter(|slug| !slug.is_empty()) else {
            continue;
        };
        let (tenant, category) = place(tag);
        match taken.get(&(tenant, category.clone(), slug.clone())) {
            Some(holder) if *holder != tag.id => {
                let of = match files.get(holder) {
                    Some(file) => format!("the tag of {file}"),
                    None => format!("the tag {holder}"),
                };
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!(
                        "the slug '{slug}' is taken in the category '{category}': {of} has it"
                    ),
                });
            }
            _ => {
                if let Some((tenant, category, Some(old))) = stored.get(&tag.id) {
                    taken.remove(&(*tenant, category.clone(), old.clone()));
                }
                taken.insert((tenant, category, slug), tag.id);
            }
        }
    }
    Ok(())
}

/// Refuse, before anything is written, a lens of a type neither the set nor the
/// site has, and one the type's fields, as the set leaves them, do not allow; it
/// may name one of the lenses `coming` with it. A lens stored as its file says is
/// not judged, for its type may have changed since; without a type, for a plugin
/// ships a lens for a type a site need not have, it is passed over with a warning.
async fn validate_lenses(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    coming: &BTreeSet<String>,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    result: &mut ConfigOpResult,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    let Some(lenses) = parsed.remove(entity_types::LENS) else {
        return Ok(());
    };
    let mut kept = Vec::new();
    for pe in lenses {
        let ConfigEntity::Lens(lens) = &pe.entity else {
            continue;
        };
        let in_set = parsed
            .get(entity_types::ITEM_TYPE)
            .into_iter()
            .flatten()
            .filter_map(|pe| pe.entity.as_item_type())
            .find(|t| t.type_name == lens.item_type);
        let stored = match in_set {
            Some(_) => None,
            None => crate::models::ItemType::find_by_type(pool, &lens.item_type).await?,
        };
        let held = storage.load(entity_types::LENS, &pe.entity.id()).await?;
        let unchanged = same_as_stored(pool, held.as_ref(), &pe).await?;
        let problem = match in_set.or(stored.as_ref()) {
            Some(_) if unchanged => None,
            Some(item_type) => super::field_definitions(item_type).map_or_else(
                |e| Some(format!("{e:#}")),
                |fields| {
                    let errors = crate::display::lens::validate_beside(
                        &lens.lens,
                        &lens.config(),
                        &fields,
                        coming,
                    );
                    (!errors.is_empty()).then(|| lens.refusal(&errors))
                },
            ),
            None if unchanged => {
                result.warnings.push(format!(
                    "skipped {}: there is no item type '{}', and the lens is stored as the \
                     file says",
                    pe.filename, lens.item_type
                ));
                result.skipped += 1;
                continue;
            }
            None => Some(lens.unknown_type()),
        };
        if let Some(error) = problem {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            });
        }
        kept.push(pe);
    }
    if !kept.is_empty() {
        parsed.insert(entity_types::LENS.to_string(), kept);
    }
    Ok(())
}

/// Say of each category an import without `--site` makes on the main site that
/// another site has one of the name, which stays as it is: a set exported while
/// every site's categories were in one list may hold such a file.
async fn warn_of_other_sites_categories(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let ids: Vec<String> = parsed
        .get(entity_types::CATEGORY)
        .into_iter()
        .flatten()
        .map(|pe| pe.entity.id())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let elsewhere: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.id::text, string_agg(t.machine_name, ', ' ORDER BY t.machine_name) \
         FROM category c JOIN tenant t ON t.id = c.tenant_id WHERE c.id = ANY($1) \
         GROUP BY c.id HAVING NOT bool_or(c.tenant_id = $2) ORDER BY c.id",
    )
    .bind(&ids)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to read which sites have the categories of the set")?;
    for (id, sites) in elsewhere {
        warnings.push(format!(
            "the category '{id}' is made on the main site; the one of that name on {sites} stays \
             as it is"
        ));
    }
    Ok(())
}

/// The command that gives the site imported into a copy of the main site's category
/// `id`: `None` for an import into no site, and when the main site has none, or one
/// that belongs to an owner, which no site copies.
async fn give_the_category(pool: &PgPool, id: &str) -> Option<String> {
    let site = crate::tenant_scope::site_host_tenant()?;
    let there: std::result::Result<bool, _> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM category \
         WHERE tenant_id = $1 AND id = $2 AND owner_type IS NULL)",
    )
    .bind(DEFAULT_TENANT_ID)
    .bind(id)
    .fetch_one(pool)
    .await;
    if !there.unwrap_or(false) {
        return None;
    }
    let names = site_machine_names(pool, &[site]).await;
    Some(format!(
        "trovato site adopt-template {} category {id}",
        names.get(&site)?
    ))
}

/// The tag type of each category in `ids` that this request's site has (the main
/// site outside a request), and whether the category has a tag.
async fn tag_types_of(pool: &PgPool, ids: &[String]) -> Result<HashMap<String, (String, bool)>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT c.id::text, c.tag_type::text, \
                EXISTS (SELECT 1 FROM item i WHERE i.category_id = c.id \
                        AND i.tenant_id = c.tenant_id AND i.kind = $3) \
         FROM category c WHERE c.id = ANY($1) AND c.tenant_id = $2",
    )
    .bind(ids)
    // Another site's category of the name may have another tag type.
    .bind(crate::tenant_scope::write_tenant())
    .bind(crate::content::kind::TAG_CODE)
    .fetch_all(pool)
    .await
    .context("failed to read the tag types of the categories")?;
    Ok(rows
        .into_iter()
        .map(|(id, tag_type, tags)| (id, (tag_type, tags)))
        .collect())
}

/// Refuse a category file whose `tag_type` the import cannot give the category: the
/// site has no item type of kind tag of that name and the set brings none (only the
/// main site can take one from a set: what a site writes itself is content), or the
/// stored category has tags, which keep the type they have. Before the first write,
/// so that no tag is made of another type than its file means.
async fn validate_category_tag_types(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<()> {
    use crate::content::kind::TAG_KIND;

    let named: Vec<(&str, String, &str)> = parsed
        .get(entity_types::CATEGORY)
        .into_iter()
        .flatten()
        .filter_map(|pe| {
            let tag_type = pe.category_tag_type.as_deref()?;
            Some((pe.filename.as_str(), pe.entity.id(), tag_type))
        })
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    let brought: HashMap<&str, &str> = parsed
        .get(entity_types::ITEM_TYPE)
        .into_iter()
        .flatten()
        .filter_map(|pe| pe.entity.as_item_type())
        .map(|t| (t.type_name.as_str(), t.kind.as_str()))
        .collect();
    let wanted: Vec<&str> = named.iter().map(|(_, _, tag_type)| *tag_type).collect();
    let site = crate::tenant_scope::write_tenant();
    let there: HashSet<String> = sqlx::query_scalar(
        "SELECT type::text FROM item_types_of($2) WHERE type = ANY($1) AND kind = $3",
    )
    .bind(&wanted)
    .bind(site)
    .bind(TAG_KIND)
    .fetch_all(pool)
    .await
    .context("failed to read the tag types of the site")?
    .into_iter()
    .collect();
    let ids: Vec<String> = named.iter().map(|(_, id, _)| id.clone()).collect();
    let stored = tag_types_of(pool, &ids).await?;
    for (filename, id, tag_type) in named {
        let known = match brought.get(tag_type) {
            Some(kind) => {
                *kind == TAG_KIND && (site == DEFAULT_TENANT_ID || there.contains(tag_type))
            }
            None => there.contains(tag_type),
        };
        let error = if !known {
            let first = match site {
                DEFAULT_TENANT_ID => "add that tag type first".to_string(),
                _ => match site_machine_names(pool, &[site]).await.get(&site) {
                    Some(name) => format!(
                        "if the main site has it, give the site a copy with `trovato site \
                         adopt-template {name} item_type {tag_type}`"
                    ),
                    None => "add that tag type first".to_string(),
                },
            };
            format!(
                "the tags of the category '{id}' are of the tag type '{tag_type}', which the site \
                 does not have and this import does not give it: {first}, then import again"
            )
        } else {
            match stored.get(&id) {
                Some((has, true)) if has != tag_type => crate::models::CategoryRefused::HasTags {
                    id,
                    has: has.clone(),
                    wanted: tag_type.to_string(),
                }
                .to_string(),
                _ => continue,
            }
        };
        failures.push(ConfigImportFailure {
            filename: filename.to_string(),
            error,
        });
    }
    Ok(())
}

/// Resolve every reference the import set makes, against the set and then the
/// database. Reads only — this runs before the first write so that an
/// unresolvable reference aborts the whole import instead of silently skipping
/// one entity.
async fn validate_references(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let known_categories: HashSet<String> = parsed
        .get(entity_types::CATEGORY)
        .map(|cats| {
            cats.iter()
                .filter_map(|pe| pe.entity.as_category().map(|c| c.id.clone()))
                .collect()
        })
        .unwrap_or_default();
    let known_item_types: HashSet<String> = parsed
        .get(entity_types::ITEM_TYPE)
        .map(|its| {
            its.iter()
                .filter_map(|pe| pe.entity.as_item_type().map(|it| it.type_name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let known_tags: HashSet<Uuid> = parsed
        .get(entity_types::TAG)
        .map(|tags| {
            tags.iter()
                .filter_map(|pe| pe.entity.as_tag().map(|t| t.id))
                .collect()
        })
        .unwrap_or_default();

    if let Some(tags) = parsed.get(entity_types::TAG) {
        for pe in tags {
            let Some(tag) = pe.entity.as_tag() else {
                continue;
            };

            if !known_categories.contains(&tag.category_id) {
                match storage.load(entity_types::CATEGORY, &tag.category_id).await {
                    Ok(Some(_)) => {}
                    Ok(None) => failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: match give_the_category(pool, &tag.category_id).await {
                            Some(command) => format!(
                                "the site has no category '{}', and the main site has one: give \
                                 the site a copy with `{command}`, then import again",
                                tag.category_id
                            ),
                            None => format!(
                                "category '{}' not found in import set or database",
                                tag.category_id
                            ),
                        },
                    }),
                    Err(e) => failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!("failed to verify category '{}': {e:#}", tag.category_id),
                    }),
                }
            }

            for parent_id in &pe.tag_parents {
                if *parent_id == tag.id {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: "tag references itself as parent".to_string(),
                    });
                    continue;
                }
                if known_tags.contains(parent_id) {
                    continue;
                }
                match storage
                    .load(entity_types::TAG, &parent_id.to_string())
                    .await
                {
                    Ok(Some(_)) => {}
                    Ok(None) => failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!(
                            "parent tag {parent_id} not found in import set or database"
                        ),
                    }),
                    Err(e) => failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!("failed to verify parent tag {parent_id}: {e:#}"),
                    }),
                }
            }
        }
    }

    if let Some(configs) = parsed.get(entity_types::SEARCH_FIELD_CONFIG) {
        for pe in configs {
            let Some(sfc) = pe.entity.as_search_field_config() else {
                continue;
            };
            if known_item_types.contains(&sfc.bundle) {
                continue;
            }
            match storage.load(entity_types::ITEM_TYPE, &sfc.bundle).await {
                Ok(Some(_)) => {}
                Ok(None) => failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!(
                        "bundle '{}' not found in import set or database",
                        sfc.bundle
                    ),
                }),
                Err(e) => failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!("failed to verify bundle '{}': {e:#}", sfc.bundle),
                }),
            }
        }
    }

    validate_menu_link_parents(storage, parsed, failures).await;
    validate_role_permissions(pool, parsed, failures).await;
    validate_workflow(pool, parsed, failures).await;
    let found = failures.len();
    validate_moderation_workflows(pool, parsed, failures).await;
    // The items are judged by the workflows the set leaves, which must be
    // usable first.
    if failures.len() == found {
        validate_moderated_items(pool, parsed, failures).await;
    }
    let none = crate::content::field_kinds::FieldKinds::default();
    // A kind counts when its plugin is enabled once the set is imported.
    let incoming: Vec<super::ConfigPluginStatus> = parsed
        .get(entity_types::PLUGIN_STATUS)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::PluginStatus(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    let kinds = match plugin_config::enabled_after(pool, &incoming).await {
        Ok(enabled) => storage
            .field_kinds()
            .unwrap_or(&none)
            .retain_plugins(|plugin| enabled.get(plugin).copied().unwrap_or(true)),
        Err(_) => storage.field_kinds().unwrap_or(&none).clone(),
    };
    validate_item_translations(storage, pool, parsed, failures).await;
    validate_kernels_own_types(pool, parsed, failures).await;
    validate_comment_types(pool, parsed, failures).await;
    validate_translated_fields(pool, parsed, failures).await;
    validate_item_type_fields(parsed, &kinds, failures);
    validate_item_comment_modes(parsed, failures);
    validate_item_field_values(pool, parsed, &kinds, failures).await;
    validate_tag_field_values(pool, parsed, &kinds, failures).await;
}

/// Refuse a translation file that holds what the translate screen refuses
/// ([`crate::content::translation::refusal`]): of a comment, into the item's own
/// language, without a title. Before anything is written, so `--dry-run` says
/// so too. The write asks again.
///
/// An item is judged as the set leaves it: in the language its file gives it,
/// or else the stored one.
///
/// An item that is not there and a language the site does not have are left to
/// the write, which refuses that one file. Deleting an item leaves its
/// translations behind, so the export of an ordinary site holds such files, and
/// they must not keep the rest of the set out. Nor is a file refused that is
/// what is stored: the write leaves it alone ([`super::same_words`]).
async fn validate_item_translations(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    use crate::content::TranslationRefused;
    use crate::content::translation::{Original, refusal};

    let translations: Vec<(&str, &super::ConfigItemTranslation)> = parsed
        .get(entity_types::ITEM_TRANSLATION)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::ItemTranslation(t) => Some((pe.filename.as_str(), t)),
            _ => None,
        })
        .collect();
    let Some((first, _)) = translations.first() else {
        return;
    };
    let ids: Vec<Uuid> = translations.iter().map(|(_, t)| t.item_id).collect();
    let mut originals: HashMap<Uuid, Original> = match sqlx::query_as::<_, (Uuid, String, i16)>(
        "SELECT id, language, kind FROM item WHERE id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, language, kind)| (id, Original { language, kind }))
            .collect(),
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: (*first).to_string(),
                error: format!("failed to read the translated items: {e:#}"),
            });
            return;
        }
    };
    for pe in parsed.get(entity_types::ITEM).into_iter().flatten() {
        let ConfigEntity::Item(item) = &pe.entity else {
            continue;
        };
        // The kind of an item is never changed by an import, and one of a kind
        // that has a host is not imported.
        originals
            .entry(item.id)
            .and_modify(|original| original.language.clone_from(&item.language))
            .or_insert_with(|| Original {
                language: item.language.clone(),
                kind: crate::content::kind::CONTENT_CODE,
            });
    }
    for (filename, t) in translations {
        let original = originals.get(&t.item_id);
        match refusal(original, true, &t.language, &t.title, &t.fields) {
            None | Some(TranslationRefused::NoItem) => {}
            Some(refused) => {
                let id = format!("{}.{}", t.item_id, t.language);
                let error = match storage.load(entity_types::ITEM_TRANSLATION, &id).await {
                    Ok(stored) if super::same_words(stored.as_ref(), t) => continue,
                    Ok(_) => super::translation_refusal(t, refused),
                    Err(e) => format!("failed to read the stored translation: {e:#}"),
                };
                failures.push(ConfigImportFailure {
                    filename: filename.to_string(),
                    error,
                });
            }
        }
    }
}

/// Refuse an imported item whose `comment_mode` is not one the item form
/// offers, rather than store it as "inherit" and leave comments as the type
/// has them.
fn validate_item_comment_modes(
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    for pe in parsed.get(entity_types::ITEM).into_iter().flatten() {
        if let ConfigEntity::Item(item) = &pe.entity
            && let Some(mode) = &item.comment_mode
            && !["inherit", "open", "closed", "hidden"].contains(&mode.as_str())
        {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!(
                    "comment_mode '{mode}' is not one of inherit, open, closed or hidden"
                ),
            });
        }
    }
}

/// Fail every tile file that could not be stored ([`tile_store::refusals`]):
/// found only at its save, the menu tile it replaces would be gone already.
async fn validate_tiles(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let files: Vec<(&str, &Tile)> = parsed
        .get(entity_types::TILE)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Tile(tile) => Some((pe.filename.as_str(), tile)),
            _ => None,
        })
        .collect();
    if files.is_empty() {
        return;
    }
    let tiles: Vec<&Tile> = files.iter().map(|(_, tile)| *tile).collect();
    match tile_store::refusals(pool, &tiles).await {
        Ok(refused) => {
            for (id, error) in refused {
                for (filename, _) in files.iter().filter(|(_, tile)| tile.id == id) {
                    failures.push(ConfigImportFailure {
                        filename: (*filename).to_string(),
                        error: error.clone(),
                    });
                }
            }
        }
        Err(e) => failures.push(ConfigImportFailure {
            filename: "(tiles)".to_string(),
            error: format!("{e:#}"),
        }),
    }
}

/// Fail every item type file that would drop a field holding values: an
/// import never deletes content ([`crate::content::type_import`]). And one of the
/// profile type with a field that would show links people entered in another
/// ([`crate::content::profile_kind::links_left`]). Read
/// before the first write, so the whole set stops; the write itself checks
/// again under the type's lock.
async fn validate_removed_fields(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let site = crate::tenant_scope::write_tenant();
    for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
        let Some(item_type) = pe.entity.as_item_type() else {
            continue;
        };
        let stored = match ItemType::find_by_type(pool, &item_type.type_name).await {
            Ok(Some(stored)) => stored,
            Ok(None) => continue,
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!("failed to read the stored type: {e:#}"),
                });
                continue;
            }
        };
        if stored.kind == crate::content::kind::PROFILE_KIND {
            let left = async {
                let mut conn = pool.acquire().await?;
                let (from, to) = (&stored.settings, &item_type.settings);
                crate::content::profile_kind::links_left(&mut conn, Some(site), from, to).await
            };
            let error = match left.await {
                Ok(left) => left.map(|left| format!("{left}.")),
                Err(e) => Some(format!("{e:#}")),
            };
            failures.extend(error.map(|error| ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            }));
        }
        let removed =
            crate::content::type_import::removed_fields(&stored.settings, &item_type.settings);
        if removed.is_empty() {
            continue;
        }
        match crate::content::type_import::count_holding_in(
            pool,
            site,
            &item_type.type_name,
            &removed,
        )
        .await
        {
            Ok(counts) => {
                for field in &removed {
                    let count = counts.get(field).copied().unwrap_or(0);
                    if count > 0 {
                        failures.push(ConfigImportFailure {
                            filename: pe.filename.clone(),
                            error: crate::content::type_import::held_message(
                                &item_type.type_name,
                                field,
                                count,
                            ),
                        });
                    }
                }
            }
            Err(e) => failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!("failed to count the values of the removed fields: {e:#}"),
            }),
        }
    }
}

/// Refuse an imported item type that would turn one of the kernel's own (a
/// comment's, a menu link's, a translation's) into a type of another kind
/// ([`crate::models::ItemType::kernels_own_problem`]).
async fn validate_kernels_own_types(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
        let Some(t) = pe.entity.as_item_type() else {
            continue;
        };
        let error =
            match crate::models::ItemType::kernels_own_problem(pool, &t.type_name, &t.kind).await {
                Ok(None) => continue,
                Ok(Some(problem)) => problem,
                Err(e) => format!("failed to verify item type '{}': {e:#}", t.type_name),
            };
        failures.push(ConfigImportFailure {
            filename: pe.filename.clone(),
            error,
        });
    }
}

/// Refuse an imported comment type that is not one ([`comment_type_problem`]),
/// and an imported type whose items' comments would be of a type that is no
/// comment type once the set is in: not in the set, and not stored.
async fn validate_comment_types(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    use crate::content::comment_fields::{COMMENT_TYPE_SETTING, type_of};
    use crate::content::{comment_kind::COMMENT_TYPE, kind::COMMENT_KIND};
    let incoming: HashMap<&str, &ItemType> = parsed
        .get(entity_types::ITEM_TYPE)
        .into_iter()
        .flatten()
        .filter_map(|pe| pe.entity.as_item_type())
        .map(|t| (t.type_name.as_str(), t))
        .collect();
    for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
        let Some(t) = pe.entity.as_item_type() else {
            continue;
        };
        if t.kind == COMMENT_KIND
            && let Some(problem) = match comment_type_problem(t) {
                Some(problem) => Some(problem),
                None => comment_type_of_no_site(pool, t).await,
            }
        {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!("item type '{}': {problem}", t.type_name),
            });
        }
        if t.settings
            .get(COMMENT_TYPE_SETTING)
            .is_none_or(serde_json::Value::is_null)
        {
            continue;
        }
        let named = type_of(Some(&t.settings));
        if named == COMMENT_TYPE {
            continue;
        }
        let kind = match incoming.get(named) {
            Some(t) => Ok(Some(t.kind.clone())),
            None => ItemType::find_by_type(pool, named)
                .await
                .map(|found| found.map(|row| row.kind)),
        };
        let error = match kind {
            Ok(Some(kind)) if kind == COMMENT_KIND => continue,
            Ok(_) => format!(
                "item type '{}': `{COMMENT_TYPE_SETTING}` names '{named}', which is no comment type \
                 of this site or of the import",
                t.type_name
            ),
            Err(e) => format!("failed to look up the comment type '{named}': {e:#}"),
        };
        failures.push(ConfigImportFailure {
            filename: pe.filename.clone(),
            error,
        });
    }
}

/// Why the request's site cannot be given the comment type `item_type`: a site
/// writes content types itself, and has the comment types it was given, which it
/// changes. The main site makes new ones.
async fn comment_type_of_no_site(pool: &PgPool, item_type: &ItemType) -> Option<String> {
    crate::tenant_scope::site_host_tenant()?;
    match ItemType::exists(pool, &item_type.type_name).await {
        Ok(true) => None,
        Ok(false) => Some(format!(
            "this site has no comment type of that name, and only the main site makes one; an \
             operator gives the site a copy with `trovato site adopt-template <site> item_type {}`",
            item_type.type_name
        )),
        Err(e) => Some(format!("failed to look for the comment type: {e:#}")),
    }
}

/// What makes `item_type`, of the kind comment, no comment type: one of the
/// fields every comment has is not there or has a limit, which nothing honours,
/// or it has one no comment can have.
fn comment_type_problem(item_type: &ItemType) -> Option<String> {
    use crate::content::comment_fields::{OWN, definitions_problem};
    use crate::content::field_limits::FieldLimits;
    let fields = crate::content::type_registry::definitions_of(&item_type.settings);
    OWN.iter()
        .find(|own| !fields.iter().any(|f| f.field_name == **own))
        .map(|own| format!("a comment type has the field '{own}', and this one does not"))
        .or_else(|| {
            let limited = fields.iter().find(|f| {
                OWN.contains(&f.field_name.as_str())
                    && (FieldLimits::check(&f.settings).is_err()
                        || !FieldLimits::from_settings(&f.settings).is_open())
            })?;
            Some(format!(
                "field '{}': `settings.access` limits a field a comment type adds, and this one is \
                 a comment's own, which everybody who reads the comment is shown. Take `access` \
                 out of it",
                limited.field_name
            ))
        })
        .or_else(|| definitions_problem(&fields))
}

/// The most translations a refusal of an import names.
const HELD_NAMED: i64 = 5;

/// Refuse an imported item type that would make less of a field translated
/// while translations hold a value of their own there: readers of those
/// languages would get the original's. The upgrade that made translations items
/// turned the setting on for such a field, so a file from before it does this.
/// Whoever means it says so on the field's form, and imports again.
async fn validate_translated_fields(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
        let Some(item_type) = pe.entity.as_item_type() else {
            continue;
        };
        match translated_fields_problems(pool, item_type).await {
            Ok(problems) => {
                failures.extend(problems.into_iter().map(|error| ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error,
                }));
            }
            Err(e) => failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!(
                    "failed to look for translated values of '{}': {e:#}",
                    item_type.type_name
                ),
            }),
        }
    }
}

/// What [`validate_translated_fields`] refuses of one type, a message for each
/// field.
async fn translated_fields_problems(
    pool: &PgPool,
    item_type: &crate::models::ItemType,
) -> Result<Vec<String>> {
    use crate::content::translation::{Part, values_held};
    use crate::content::type_registry::definitions_of;

    let Some(stored) = crate::models::ItemType::find_by_type(pool, &item_type.type_name).await?
    else {
        return Ok(Vec::new());
    };
    let after = definitions_of(&item_type.settings);
    let mut problems = Vec::new();
    let mut conn = pool.acquire().await?;
    for before in definitions_of(&stored.settings) {
        let Some(field) = after.iter().find(|f| f.field_name == before.field_name) else {
            continue;
        };
        let (count, first) = values_held(
            &mut conn,
            &item_type.type_name,
            crate::tenant_scope::write_tenant(),
            &field.field_name,
            (Part::of(&before), Part::of(field)),
            HELD_NAMED,
        )
        .await?;
        if count == 0 {
            continue;
        }
        let named: Vec<String> = first
            .iter()
            .map(|t| format!("item {} in '{}'", t.item_id, t.language))
            .collect();
        problems.push(format!(
            "field '{}': {count} translation(s) hold a value of their own, which would not be \
             shown any more ({}{}). Export the type to keep its `translatable` setting, or \
             choose what is translated on the field's form first",
            field.field_name,
            named.join(", "),
            if count > HELD_NAMED { ", ..." } else { "" },
        ));
    }
    Ok(problems)
}

/// Refuse an imported item type whose field definitions the kernel cannot
/// hold ([`crate::content::field_values::field_definition_problem`]), or whose
/// rules across fields and title constraints it cannot
/// ([`crate::content::rules::type_problem`]), as the admin forms, the type
/// registry and a plugin's declaration refuse them.
fn validate_item_type_fields(
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    kinds: &crate::content::field_kinds::FieldKinds,
    failures: &mut Vec<ConfigImportFailure>,
) {
    for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
        let Some(item_type) = pe.entity.as_item_type() else {
            continue;
        };
        let definitions: Vec<FieldDefinition> = item_type
            .settings
            .get("fields")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| serde_json::from_value(d.clone()).ok())
            .collect();
        for field in &definitions {
            // A plugin kind is accepted when its plugin is enabled, and
            // refused otherwise, with the message every write gives.
            if let trovato_sdk::types::FieldType::Plugin { kind } = &field.field_type
                && kinds.get(kind).is_none()
            {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!(
                        "field '{}': {}",
                        field.field_name,
                        crate::content::field_kinds::unavailable_message(kind)
                    ),
                });
            }
            if let Some(problem) = crate::content::field_values::field_definition_problem(field) {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!("field '{}': {problem}", field.field_name),
                });
            }
        }
        if let Some(problem) =
            crate::content::rules::type_problem(&definitions, &item_type.settings)
        {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: problem,
            });
        }
    }
}

/// Put every imported item's field values in their canonical shape
/// ([`crate::content::field_value::canonicalize_field_values`]: a
/// Telephone's `e164`, a Link without its empty members), as every other
/// write path does, then run them through the judgement every item write
/// gets ([`crate::content::item_checks::check_write`]): constraints, shape,
/// cardinality, and that a `CategoryReference` field holds tags of its
/// category. Before the first write, so a refused value imports nothing, and
/// what is written is what passed. An item the database already holds is
/// judged as an update: a value it keeps as stored is not judged again, and
/// it is judged by the type it is stored as, which the write keeps.
///
/// A type and a tag count when they are in the set or already in the
/// database; the set wins, as it is what the import is about to write. One
/// query for the types the set does not carry, one for the tags and one for
/// the stored items.
async fn validate_item_field_values(
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    kinds: &crate::content::field_kinds::FieldKinds,
    failures: &mut Vec<ConfigImportFailure>,
) {
    use crate::content::field_values;

    let Some(first_filename) = parsed
        .get(entity_types::ITEM)
        .and_then(|items| items.first())
        .map(|pe| pe.filename.clone())
    else {
        return;
    };
    // An item the target already holds is an update: a value it keeps as
    // stored is not judged again, as on every other write path. It keeps
    // its stored type too (the import refuses only a change of kind), so it
    // is judged by that type's definitions and rules, not the type the set
    // names.
    let ids: Vec<Uuid> = parsed
        .get(entity_types::ITEM)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Item(item) => Some(item.id),
            _ => None,
        })
        .collect();
    let stored: HashMap<Uuid, (String, String, serde_json::Value, i16)> = match sqlx::query_as::<
        _,
        (Uuid, String, String, serde_json::Value, i16),
    >(
        "SELECT id, type, title, fields, status FROM item WHERE id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, item_type, title, fields, status)| (id, (item_type, title, fields, status)))
            .collect(),
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: first_filename,
                error: format!("failed to read the stored items the set updates: {e:#}"),
            });
            return;
        }
    };
    let type_of = |item: &ConfigItem| -> String {
        stored
            .get(&item.id)
            .map_or_else(|| item.item_type.clone(), |(t, ..)| t.clone())
    };

    let item_types: Vec<String> = parsed
        .get(entity_types::ITEM)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Item(item) => Some(type_of(item)),
            _ => None,
        })
        .collect();
    if item_types.is_empty() {
        return;
    }

    let parse_fields = |fields: Option<&serde_json::Value>| -> Vec<FieldDefinition> {
        fields
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| serde_json::from_value(d.clone()).ok())
            .collect()
    };
    // Each type's field definitions, and its rules across fields and title
    // constraints.
    let type_checks = |name: &str,
                       settings: &serde_json::Value,
                       title_label: Option<&str>|
     -> (Vec<FieldDefinition>, crate::content::rules::TypeRules) {
        let defs = parse_fields(settings.get("fields"));
        let rules =
            crate::content::rules::TypeRules::from_settings(name, settings, &defs, title_label);
        (defs, rules)
    };
    let mut definitions: HashMap<String, (Vec<FieldDefinition>, crate::content::rules::TypeRules)> =
        parsed
            .get(entity_types::ITEM_TYPE)
            .into_iter()
            .flatten()
            .filter_map(|pe| pe.entity.as_item_type())
            .map(|t| {
                (
                    t.type_name.clone(),
                    type_checks(&t.type_name, &t.settings, t.title_label.as_deref()),
                )
            })
            .collect();
    let missing: Vec<String> = item_types
        .into_iter()
        .filter(|t| !definitions.contains_key(t))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !missing.is_empty() {
        match sqlx::query_as::<_, (String, serde_json::Value, Option<String>)>(
            "SELECT type, settings, title_label FROM item_types_of($2) WHERE type = ANY($1)",
        )
        .bind(&missing)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(pool)
        .await
        {
            Ok(rows) => definitions.extend(rows.into_iter().map(|(name, settings, label)| {
                let checks = type_checks(&name, &settings, label.as_deref());
                (name, checks)
            })),
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename: first_filename,
                    error: format!("failed to read the item types the items use: {e}"),
                });
                return;
            }
        }
    }

    for pe in parsed.get_mut(entity_types::ITEM).into_iter().flatten() {
        if let ConfigEntity::Item(item) = &mut pe.entity
            && let Some((defs, _)) = definitions.get(&type_of(item))
        {
            crate::content::field_value::canonicalize_field_values(
                &mut item.fields,
                defs,
                None,
                kinds,
            );
        }
    }

    let items: Vec<(&ParsedEntity, &ConfigItem)> = parsed
        .get(entity_types::ITEM)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Item(item) => Some((pe, item)),
            _ => None,
        })
        .collect();

    let mut categories: HashMap<Uuid, String> = parsed
        .get(entity_types::TAG)
        .into_iter()
        .flatten()
        .filter_map(|pe| pe.entity.as_tag())
        .map(|t| (t.id, t.category_id.clone()))
        .collect();
    let unknown: Vec<Uuid> = items
        .iter()
        .flat_map(|(_, item)| {
            definitions
                .get(&item.item_type)
                .map(|(defs, _)| field_values::category_tag_ids(&item.fields, defs, None))
                .unwrap_or_default()
        })
        .filter(|id| !categories.contains_key(id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !unknown.is_empty() {
        let found = match pool.acquire().await {
            Ok(mut conn) => field_values::tag_categories(&mut conn, &unknown).await,
            Err(e) => Err(e.into()),
        };
        match found {
            Ok(found) => categories.extend(found),
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename: items[0].0.filename.clone(),
                    error: format!("failed to read the tags the items name: {e:#}"),
                });
                return;
            }
        }
    }

    // The items the links and media fields name: one the set brings counts, and
    // one query says which of the others the site has.
    let brought: HashMap<Uuid, String> = items
        .iter()
        .map(|(_, item)| (item.id, type_of(item)))
        .collect();
    let targets_of = |item: &ConfigItem| -> Vec<field_values::LinkTarget> {
        let Some((defs, _)) = definitions.get(&type_of(item)) else {
            return Vec::new();
        };
        let previous = stored.get(&item.id).map(|(_, _, fields, _)| fields);
        field_values::link_targets(&item.fields, defs, previous)
    };
    let elsewhere: Vec<Uuid> = items
        .iter()
        .flat_map(|(_, item)| targets_of(item))
        .map(|target| target.item)
        .filter(|id| !brought.contains_key(id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let named = if elsewhere.is_empty() {
        HashMap::new()
    } else {
        let found = match pool.acquire().await {
            Ok(mut conn) => field_values::named_items(&mut conn, &elsewhere).await,
            Err(e) => Err(e.into()),
        };
        match found {
            Ok(found) => found,
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename: items[0].0.filename.clone(),
                    error: format!("{e:#}"),
                });
                return;
            }
        }
    };

    for (pe, item) in items {
        let Some((defs, type_rules)) = definitions.get(&type_of(item)) else {
            continue;
        };
        let links = targets_of(item);
        let stored = stored.get(&item.id);
        // The one judgement every item write runs: constraints, then shape,
        // cardinality and categories, then the type's rules and title
        // constraints.
        let mut errors = crate::content::item_checks::check_write(
            defs,
            type_rules,
            Some(&item.fields),
            stored.map(|(_, _, fields, _)| fields),
            crate::content::item_checks::Titles {
                input: &item.title,
                stored: stored.map(|(_, title, _, _)| title.as_str()),
                status: Some(item.status),
                stored_status: stored.map(|(_, _, _, status)| *status),
            },
            &categories,
            kinds,
        );
        errors.extend(links.iter().filter_map(|l| match brought.get(&l.item) {
            Some(item_type) => l.known_problem(item_type),
            None => l.problem(named.get(&l.item)),
        }));
        if !errors.is_empty() {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: field_values::InvalidFieldValues(errors).to_string(),
            });
        }
    }
}

/// Refuse a tag file whose `fields` hold a value its tag type refuses, as
/// [`validate_item_field_values`] does an item's: the fields the type adds
/// beyond a tag's own, judged by the one check every item write runs, with
/// the tag's other fields as the import leaves them. Before the first write,
/// so a refused value imports nothing. A value the tag keeps as stored is not
/// judged again; a kept value is written in its field's own shape.
///
/// A stored tag is judged by its own type, which an import leaves as it is, and a
/// new one by its category's: the one the category's file names, else the one the
/// category has on the site imported into, else `tag`. A type in the set wins over
/// the stored one. One query for the categories, one for the types the set does not carry, one for the
/// stored tags, and one each for the tags and the items the values name.
async fn validate_tag_field_values(
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    kinds: &crate::content::field_kinds::FieldKinds,
    failures: &mut Vec<ConfigImportFailure>,
) {
    use crate::content::{field_values, tag_kind};

    let tags: Vec<(Uuid, String)> = parsed
        .get(entity_types::TAG)
        .into_iter()
        .flatten()
        .filter(|pe| pe.tag_fields.is_some())
        .filter_map(|pe| pe.entity.as_tag())
        .map(|t| (t.id, t.category_id.clone()))
        .collect();
    let Some(first_filename) = parsed
        .get(entity_types::TAG)
        .into_iter()
        .flatten()
        .find(|pe| pe.tag_fields.is_some())
        .map(|pe| pe.filename.clone())
    else {
        return;
    };
    let mut fail = |error: String| {
        failures.push(ConfigImportFailure {
            filename: first_filename.clone(),
            error,
        });
    };

    let category_ids: Vec<String> = tags
        .iter()
        .map(|(_, c)| c.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut tag_types: HashMap<String, String> = match tag_types_of(pool, &category_ids).await {
        Ok(found) => found
            .into_iter()
            .map(|(id, (tag_type, _))| (id, tag_type))
            .collect(),
        Err(e) => return fail(format!("{e:#}")),
    };
    for pe in parsed.get(entity_types::CATEGORY).into_iter().flatten() {
        if let Some(tag_type) = &pe.category_tag_type {
            tag_types.insert(pe.entity.id(), tag_type.clone());
        }
    }

    let ids: Vec<Uuid> = tags.iter().map(|(id, _)| *id).collect();
    let mut own_types: HashMap<Uuid, String> = HashMap::new();
    let stored: HashMap<Uuid, (String, serde_json::Value)> =
        match sqlx::query_as::<_, (Uuid, String, serde_json::Value, String)>(
            "SELECT id, title, fields, type FROM item WHERE id = ANY($1) AND kind = $2",
        )
        .bind(&ids)
        .bind(crate::content::kind::TAG_CODE)
        .fetch_all(pool)
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .map(|(id, title, fields, tag_type)| {
                    own_types.insert(id, tag_type);
                    (id, (title, fields))
                })
                .collect(),
            Err(e) => return fail(format!("failed to read the stored tags: {e:#}")),
        };
    let type_of = |id: &Uuid, category: &str| {
        own_types
            .get(id)
            .or_else(|| tag_types.get(category))
            .cloned()
            .unwrap_or_else(|| tag_kind::TAG_TYPE.to_string())
    };

    // Each tag type's added fields, and its rules.
    let checks = |name: &str, settings: &serde_json::Value, title_label: Option<&str>| {
        let defs: Vec<FieldDefinition> = settings
            .get("fields")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| serde_json::from_value(d.clone()).ok())
            .collect();
        let rules =
            crate::content::rules::TypeRules::from_settings(name, settings, &defs, title_label);
        let added: Vec<FieldDefinition> = defs
            .into_iter()
            .filter(|d| !tag_kind::OWN_FIELDS.contains(&d.field_name.as_str()))
            .collect();
        (added, rules)
    };
    let mut definitions: HashMap<String, (Vec<FieldDefinition>, crate::content::rules::TypeRules)> =
        parsed
            .get(entity_types::ITEM_TYPE)
            .into_iter()
            .flatten()
            .filter_map(|pe| pe.entity.as_item_type())
            .map(|t| {
                let judged = checks(&t.type_name, &t.settings, t.title_label.as_deref());
                (t.type_name.clone(), judged)
            })
            .collect();
    let missing: Vec<String> = tags
        .iter()
        .map(|(id, category)| type_of(id, category))
        .filter(|t| !definitions.contains_key(t))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !missing.is_empty() {
        match sqlx::query_as::<_, (String, serde_json::Value, Option<String>)>(
            "SELECT type, settings, title_label FROM item_types_of($2) WHERE type = ANY($1)",
        )
        .bind(&missing)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(pool)
        .await
        {
            Ok(rows) => definitions.extend(rows.into_iter().map(|(name, settings, label)| {
                let judged = checks(&name, &settings, label.as_deref());
                (name, judged)
            })),
            Err(e) => return fail(format!("failed to read the tag types: {e}")),
        }
    }

    // Each tag's fields as the import leaves them: the stored ones, with the
    // added ones its file names in place of the stored added ones.
    let proposed_of = |id: Uuid, fields: &serde_json::Map<String, serde_json::Value>| {
        let mut proposed: serde_json::Map<String, serde_json::Value> = stored
            .get(&id)
            .and_then(|(_, f)| f.as_object().cloned())
            .unwrap_or_default();
        proposed.retain(|name, _| tag_kind::OWN_FIELDS.contains(&name.as_str()));
        proposed.extend(fields.clone());
        serde_json::Value::Object(proposed)
    };
    let mut judged: Vec<(usize, Uuid, String, serde_json::Value)> = Vec::new();
    for (at, pe) in parsed
        .get_mut(entity_types::TAG)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let (Some(fields), Some(tag)) = (&mut pe.tag_fields, pe.entity.as_tag()) else {
            continue;
        };
        let tag_type = type_of(&tag.id, &tag.category_id);
        let Some((defs, _)) = definitions.get(&tag_type) else {
            continue;
        };
        let mut proposed = proposed_of(tag.id, fields);
        let previous = stored.get(&tag.id).map(|(_, f)| f);
        crate::content::field_value::canonicalize_field_values(
            &mut proposed,
            defs,
            previous,
            kinds,
        );
        for (name, value) in fields.iter_mut() {
            if let Some(canonical) = proposed.get(name) {
                *value = canonical.clone();
            }
        }
        judged.push((at, tag.id, tag_type, proposed));
    }

    let mut categories: HashMap<Uuid, String> = parsed
        .get(entity_types::TAG)
        .into_iter()
        .flatten()
        .filter_map(|pe| pe.entity.as_tag())
        .map(|t| (t.id, t.category_id.clone()))
        .collect();
    let previous_of = |id: &Uuid| stored.get(id).map(|(_, f)| f);
    let unknown: Vec<Uuid> = judged
        .iter()
        .flat_map(|(_, id, tag_type, proposed)| {
            definitions
                .get(tag_type)
                .map(|(defs, _)| field_values::category_tag_ids(proposed, defs, previous_of(id)))
                .unwrap_or_default()
        })
        .filter(|id| !categories.contains_key(id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let brought: HashMap<Uuid, String> = parsed
        .get(entity_types::ITEM)
        .into_iter()
        .flatten()
        .filter_map(|pe| match &pe.entity {
            ConfigEntity::Item(item) => Some((item.id, item.item_type.clone())),
            _ => None,
        })
        .collect();
    let targets: Vec<Vec<field_values::LinkTarget>> = judged
        .iter()
        .map(|(_, id, tag_type, proposed)| {
            definitions
                .get(tag_type)
                .map(|(defs, _)| field_values::link_targets(proposed, defs, previous_of(id)))
                .unwrap_or_default()
        })
        .collect();
    let elsewhere: Vec<Uuid> = targets
        .iter()
        .flatten()
        .map(|target| target.item)
        .filter(|id| !brought.contains_key(id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(e) => return fail(format!("failed to read the tags' references: {e:#}")),
    };
    // Without `--site` the set's tags are the main site's, and name that site's.
    let named_tags = field_values::tag_categories(&mut conn, &unknown);
    let named_tags = match crate::tenant_scope::tenant() {
        Some(_) => named_tags.await,
        None => {
            let main = crate::tenant_scope::Scope {
                tenant: DEFAULT_TENANT_ID,
                network_host: true,
            };
            crate::tenant_scope::scope(main, named_tags).await
        }
    };
    match named_tags {
        Ok(found) => categories.extend(found),
        Err(e) => return fail(format!("failed to read the tags the tags name: {e:#}")),
    }
    let named = match field_values::named_items(&mut conn, &elsewhere).await {
        Ok(found) => found,
        Err(e) => return fail(format!("{e:#}")),
    };
    drop(conn);

    let Some(files) = parsed.get(entity_types::TAG) else {
        return;
    };
    for ((at, id, tag_type, proposed), links) in judged.iter().zip(targets) {
        let (Some((defs, type_rules)), Some(pe)) = (definitions.get(tag_type), files.get(*at))
        else {
            continue;
        };
        let label = pe
            .entity
            .as_tag()
            .map(|t| t.label.as_str())
            .unwrap_or_default();
        let kept = stored.get(id);
        let mut errors = crate::content::item_checks::check_write(
            defs,
            type_rules,
            Some(proposed),
            kept.map(|(_, f)| f),
            crate::content::item_checks::Titles {
                input: label,
                stored: kept.map(|(title, _)| title.as_str()),
                status: Some(1),
                stored_status: kept.map(|_| 1),
            },
            &categories,
            kinds,
        );
        errors.extend(links.iter().filter_map(|l| match brought.get(&l.item) {
            Some(item_type) => l.known_problem(item_type),
            None => l.problem(named.get(&l.item)),
        }));
        // What the type says of a tag's own values is the tag's own writes'
        // to judge.
        errors.retain(|e| defs.iter().any(|d| d.field_name == e.field));
        if !errors.is_empty() {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: field_values::InvalidFieldValues(errors).to_string(),
            });
        }
    }
}

/// What import does with one secret.
enum SecretResolution {
    /// The target's value stands, untouched.
    Keep,
    /// No secret: the file had none and the target has none.
    Empty,
    /// Store this value.
    Set(String),
}

/// Resolve one secret from what the file holds and whether the target
/// already holds one. `expected` is the variable export would have named.
fn resolve_secret(
    column: &str,
    input: plugin_config::SecretInput,
    stored: Option<&serde_json::Value>,
    expected: &str,
    env: &SecretLookup,
) -> std::result::Result<SecretResolution, String> {
    use plugin_config::SecretInput;
    if input == SecretInput::Literal {
        return Err(format!(
            "'{column}' holds a secret in the clear, which a config set must never carry; \
             write `env:{expected}` in its place and set {expected} when importing"
        ));
    }
    if !plugin_config::is_empty_secret(stored) {
        return Ok(SecretResolution::Keep);
    }
    match input {
        SecretInput::Empty | SecretInput::Literal => Ok(SecretResolution::Empty),
        SecretInput::Reference(name) => match env(&name).filter(|v| !v.is_empty()) {
            Some(secret) => plugin_config::hash_secret(column, &secret)
                .map(SecretResolution::Set)
                .map_err(|e| format!("failed to hash '{column}': {e:#}")),
            None => Err(format!(
                "'{column}' is a secret the config set does not carry; set the environment \
                 variable {name} to its value and import again"
            )),
        },
    }
}

/// Replace every secret reference in the set with the value import will
/// store, or drop it where the target's value stands; fail each file whose
/// secret cannot be supplied. Reads only.
async fn resolve_secrets(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    parsed: &mut BTreeMap<String, Vec<ParsedEntity>>,
    env: &SecretLookup,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let mut shapes: HashMap<String, Option<plugin_config::TableShape>> = HashMap::new();
    for entities in parsed.values_mut() {
        let mut kept = Vec::with_capacity(entities.len());
        for mut pe in std::mem::take(entities) {
            let filename = pe.filename.clone();
            let mut fail = |error: String| {
                failures.push(ConfigImportFailure {
                    filename: filename.clone(),
                    error,
                });
            };
            match &mut pe.entity {
                ConfigEntity::Variable { key, value } if is_secret_variable_key(storage, key) => {
                    let expected = plugin_config::secret_env_name(
                        entity_types::VARIABLE,
                        key,
                        SECRET_VARIABLE_COLUMN,
                    );
                    let stored = match crate::models::SiteConfig::get(pool, key).await {
                        Ok(stored) => stored,
                        Err(e) => {
                            fail(format!("failed to read variable '{key}': {e:#}"));
                            continue;
                        }
                    };
                    let input = plugin_config::secret_input(Some(value));
                    match resolve_secret(
                        SECRET_VARIABLE_COLUMN,
                        input,
                        stored.as_ref(),
                        &expected,
                        env,
                    ) {
                        // The variable is the secret: writing nothing keeps it.
                        Ok(SecretResolution::Keep) => continue,
                        Ok(SecretResolution::Empty) => {}
                        Ok(SecretResolution::Set(secret)) => {
                            *value = serde_json::Value::String(secret);
                        }
                        Err(error) => fail(error),
                    }
                }
                ConfigEntity::PluginRow(row) => {
                    let declared = storage
                        .plugins()
                        .map(|p| p.secret_columns(&row.table))
                        .unwrap_or_default();
                    let secret = plugin_config::secret_columns_of(&declared, &row.row);
                    if secret.is_empty() {
                        kept.push(pe);
                        continue;
                    }
                    if !shapes.contains_key(&row.table) {
                        // A failure here was already reported by validation.
                        let shape = plugin_config::table_shape(pool, &row.table)
                            .await
                            .ok()
                            .flatten();
                        shapes.insert(row.table.clone(), shape);
                    }
                    let shape = shapes.get(&row.table).cloned().flatten();
                    for column in &secret {
                        let stored = match &shape {
                            Some(shape) => match plugin_config::stored_secret(
                                pool, &row.table, shape, &row.row, column,
                            )
                            .await
                            {
                                Ok(stored) => stored,
                                Err(e) => {
                                    fail(format!("{e:#}"));
                                    continue;
                                }
                            },
                            // The import is about to create the table.
                            None => None,
                        };
                        let expected = plugin_config::secret_env_name(&row.table, &row.id, column);
                        let input = plugin_config::secret_input(row.row.get(column));
                        match resolve_secret(column, input, stored.as_ref(), &expected, env) {
                            // The stored value, written back as it is: an
                            // upsert checks NOT NULL on the proposed row
                            // before it finds the existing one, so leaving
                            // the column out would fail.
                            Ok(SecretResolution::Keep) => {
                                if let Some(stored) = stored {
                                    row.row.insert(column.clone(), stored);
                                }
                            }
                            Ok(SecretResolution::Empty) => {
                                let known = shape
                                    .as_ref()
                                    .is_none_or(|s| s.columns.iter().any(|c| c == column));
                                if known {
                                    row.row.insert(
                                        column.clone(),
                                        serde_json::Value::String(String::new()),
                                    );
                                }
                            }
                            Ok(SecretResolution::Set(value)) => {
                                row.row
                                    .insert(column.clone(), serde_json::Value::String(value));
                            }
                            Err(error) => fail(error),
                        }
                    }
                }
                _ => {}
            }
            kept.push(pe);
        }
        *entities = kept;
    }
}

/// Check the plugin half of the set against the plugins on disk and the
/// database, before anything is written.
///
/// - A plugin the set enables must be on disk, built for an API this kernel
///   serves, and have every dependency enabled once the set is applied. A
///   plugin the set disables need not be on disk.
/// - A plugin config table's rows need their plugin enabled once the set is
///   applied, and, where the table already exists, must name only its columns,
///   carry the whole primary key, and hold values Postgres accepts for each
///   column. A table the import is about to create is checked when it writes.
/// - A file for a table whose declaration is unusable fails, naming why.
async fn validate_plugins(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    warnings: &mut Vec<String>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let incoming: Vec<super::ConfigPluginStatus> = parsed
        .get(entity_types::PLUGIN_STATUS)
        .map(|v| {
            v.iter()
                .filter_map(|pe| match &pe.entity {
                    ConfigEntity::PluginStatus(s) => Some(s.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let has_rows = parsed
        .values()
        .flatten()
        .any(|pe| matches!(pe.entity, ConfigEntity::PluginRow(_)));
    if incoming.is_empty() && !has_rows {
        return;
    }

    let enabled = match plugin_config::enabled_after(pool, &incoming).await {
        Ok(enabled) => enabled,
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: "(plugin status)".to_string(),
                error: format!("failed to read which plugins are enabled: {e:#}"),
            });
            return;
        }
    };
    let is_enabled = |name: &str| enabled.get(name).copied().unwrap_or(false);

    if let (Some(plugins), Some(statuses)) =
        (storage.plugins(), parsed.get(entity_types::PLUGIN_STATUS))
    {
        for pe in statuses {
            let ConfigEntity::PluginStatus(status) = &pe.entity else {
                continue;
            };
            let Some(info) = plugins.info(&status.name) else {
                if status.enabled {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!(
                            "plugin '{}' is enabled in the set, and {}",
                            status.name,
                            plugins.why_absent(&status.name)
                        ),
                    });
                } else {
                    warnings.push(format!(
                        "{}: {}; it is recorded as disabled",
                        pe.filename,
                        plugins.why_absent(&status.name)
                    ));
                }
                continue;
            };
            if !status.enabled {
                continue;
            }
            if let Err(e) = info.check_api_compatibility() {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!("{e:#}"),
                });
            }
            for dep in &info.dependencies {
                if !is_enabled(dep) {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!(
                            "plugin '{}' depends on '{dep}', which would not be enabled",
                            status.name
                        ),
                    });
                }
            }
        }
    }

    let Some(plugins) = storage.plugins() else {
        return;
    };
    let problems: HashMap<String, String> =
        plugins.problems(ENTITY_TYPE_ORDER).into_iter().collect();
    let mut shapes: HashMap<String, Option<plugin_config::TableShape>> = HashMap::new();
    for pe in parsed.values().flatten() {
        let ConfigEntity::PluginRow(row) = &pe.entity else {
            continue;
        };
        if let Some(problem) = problems.get(&row.table) {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: problem.clone(),
            });
            continue;
        }
        let owner = plugins.owner(&row.table).unwrap_or("?");
        if !is_enabled(owner) {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!(
                    "table '{}' belongs to plugin '{owner}', which would not be enabled",
                    row.table
                ),
            });
            continue;
        }
        if !shapes.contains_key(&row.table) {
            match plugin_config::table_shape(pool, &row.table).await {
                Ok(shape) => {
                    shapes.insert(row.table.clone(), shape);
                }
                Err(e) => {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!("failed to read table '{}': {e:#}", row.table),
                    });
                    continue;
                }
            }
        }
        if let Some(Some(shape)) = shapes.get(&row.table) {
            if let Err(error) = plugin_config::check_row(pool, &row.table, shape, &row.row).await {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error,
                });
                continue;
            }
            let id = plugin_config::row_id(shape, &row.row);
            if id != row.id {
                warnings.push(format!(
                    "{}: filename ID '{}' does not match content ID '{id}'",
                    pe.filename, row.id
                ));
            }
        }
    }
}

/// Every permission name an import accepts: the kernel's, every plugin
/// permission declared through `tap_perm`, and every one a role already holds.
/// One answer for role files and the workflow, so the two cannot disagree; see
/// [`validate_role_permissions`] for why each source counts.
async fn known_permissions(pool: &PgPool) -> std::result::Result<HashSet<String>, String> {
    let mut known: HashSet<String> = crate::models::role::KERNEL_PERMISSIONS
        .iter()
        .map(|p| (*p).to_string())
        .collect();
    let declared = crate::plugin::permission_registry::load_all(pool)
        .await
        .map_err(|e| format!("failed to read the declared plugin permissions: {e:#}"))?;
    known.extend(declared.into_iter().map(|p| p.name));
    let granted = Role::all_granted_permissions(pool)
        .await
        .map_err(|e| format!("failed to read the existing permission grants: {e:#}"))?;
    known.extend(granted);
    // `use <format>` for every stored text format.
    let formats = crate::content::text_format::list(pool)
        .await
        .map_err(|e| format!("failed to read the text formats: {e:#}"))?;
    known.extend(formats.iter().filter_map(|f| f.permission()));
    // `vote <kind>` and `view <kind> results` for every stored vote kind.
    let kinds = crate::votes::kinds::list(pool)
        .await
        .map_err(|e| format!("failed to read the vote kinds: {e:#}"))?;
    known.extend(
        kinds
            .iter()
            .flat_map(|k| [k.vote_permission(), k.results_permission()]),
    );
    // `use <workflow> transition <id>` for every transition of every stored
    // moderation workflow (B301), the same dynamic-permission pattern.
    let stored_workflows_value =
        crate::models::SiteConfig::get(pool, crate::content::moderation::WORKFLOWS_KEY)
            .await
            .map_err(|e| format!("failed to read the moderation workflows: {e:#}"))?;
    let stored_workflows = crate::content::moderation::all_stored(stored_workflows_value.as_ref());
    known.extend(
        crate::content::moderation::derived_permissions(&stored_workflows)
            .into_iter()
            .map(|p| p.name),
    );
    // The derived permissions of every registered content type (B306, B597).
    let types = crate::models::ItemType::list(pool)
        .await
        .map_err(|e| format!("failed to read the content types: {e:#}"))?;
    known.extend(
        types
            .iter()
            .flat_map(|t| crate::content::type_permissions::names_for_type(&t.type_name)),
    );
    // `vote <kind>` and `view <kind> results` for every stored vote kind.
    let kinds = crate::votes::kinds::list(pool)
        .await
        .map_err(|e| format!("failed to read the vote kinds: {e:#}"))?;
    known.extend(
        kinds
            .iter()
            .flat_map(|k| [k.vote_permission(), k.results_permission()]),
    );
    Ok(known)
}

/// The permissions an incoming `moderation.workflows` variable in this
/// import grants, added to `known` so a role file and a new workflow can
/// arrive in the same import ([`known_permissions`] only sees what is
/// already stored).
fn extend_with_incoming_moderation_permissions(
    known: &mut HashSet<String>,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
) {
    let Some(vars) = parsed.get(entity_types::VARIABLE) else {
        return;
    };
    for pe in vars {
        if let ConfigEntity::Variable { key, value } = &pe.entity
            && key == crate::content::moderation::WORKFLOWS_KEY
            && let Ok(workflows) = crate::content::moderation::parse_workflows(value)
        {
            known.extend(
                crate::content::moderation::derived_permissions(&workflows)
                    .into_iter()
                    .map(|p| p.name),
            );
        }
    }
}

/// Reject a `workflow.editorial` variable the kernel could not use as written.
///
/// A transition naming a stage or a permission that does not exist is never
/// usable, and at run time it is dropped with only a log line; an operator
/// would find out by an editor reporting that a move is missing. Caught here,
/// the import fails with the transition named. Stages count when they exist
/// or arrive in the same import; permissions by [`known_permissions`].
async fn validate_workflow(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let Some(workflow) = parsed.get(entity_types::VARIABLE).and_then(|vars| {
        vars.iter().find_map(|pe| match &pe.entity {
            ConfigEntity::Variable { key, value }
                if key == crate::models::workflow::WORKFLOW_KEY =>
            {
                Some((pe, value))
            }
            _ => None,
        })
    }) else {
        return;
    };
    let (pe, value) = workflow;

    let mut stages: HashSet<String> = match Stage::list_all(pool).await {
        Ok(stages) => stages.into_iter().map(|s| s.machine_name).collect(),
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!("failed to read the stages: {e:#}"),
            });
            return;
        }
    };
    if let Some(incoming) = parsed.get(entity_types::STAGE) {
        stages.extend(incoming.iter().filter_map(|pe| match &pe.entity {
            ConfigEntity::Stage(stage) => Some(stage.machine_name.clone()),
            _ => None,
        }));
    }
    let permissions = match known_permissions(pool).await {
        Ok(known) => known,
        Err(error) => {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            });
            return;
        }
    };

    for error in crate::models::workflow::problems(value, &stages, &permissions) {
        failures.push(ConfigImportFailure {
            filename: pe.filename.clone(),
            error,
        });
    }
}

/// Reject a `moderation.workflows` variable `config import` is about to
/// store (B301).
///
/// [`crate::content::moderation::problems`] catches everything the value says
/// about itself: an unknown state, a workflow with no published state, and so
/// on. This adds what needs the database and the rest of the import set:
///
/// - a content type, stored or arriving in this same import, naming a
///   moderation workflow that is in neither the incoming value nor already
///   stored;
/// - a workflow change that drops a state some stored `item_revision` of a
///   type using that workflow still holds, since nothing in this run rewrites
///   stored revisions (`UPGRADING.md`): one count query per removed state,
///   scoped to the types that use the workflow.
async fn validate_moderation_workflows(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let incoming = parsed.get(entity_types::VARIABLE).and_then(|vars| {
        vars.iter().find_map(|pe| match &pe.entity {
            ConfigEntity::Variable { key, value }
                if key == crate::content::moderation::WORKFLOWS_KEY =>
            {
                Some((pe, value.clone()))
            }
            _ => None,
        })
    });

    if let Some((pe, value)) = &incoming {
        for error in crate::content::moderation::problems(value) {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            });
        }
    }

    // A batch with neither a workflow replacement nor a content type cannot
    // change any assignment: skip the reads.
    if incoming.is_none()
        && parsed
            .get(entity_types::ITEM_TYPE)
            .is_none_or(Vec::is_empty)
    {
        return;
    }

    let stored_value =
        match crate::models::SiteConfig::get(pool, crate::content::moderation::WORKFLOWS_KEY).await
        {
            Ok(value) => value,
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename: "(moderation workflows)".to_string(),
                    error: format!("failed to read the stored moderation workflows: {e:#}"),
                });
                return;
            }
        };

    // The workflows this import set can actually supply: the incoming value
    // if there is one, else what is already stored.
    let effective: HashMap<String, crate::content::moderation::ModerationWorkflow> =
        match &incoming {
            Some((_, value)) => crate::content::moderation::all_stored(Some(value)),
            None => crate::content::moderation::all_stored(stored_value.as_ref()),
        }
        .into_iter()
        .map(|w| (w.id.clone(), w))
        .collect();

    // Every moderated type, stored or incoming, and the workflow id it names.
    let mut type_workflow: HashMap<String, String> = HashMap::new();
    match ItemType::list(pool).await {
        Ok(rows) => {
            for row in rows {
                if crate::content::moderation::is_moderated(&row.type_name, &row.settings) {
                    type_workflow.insert(
                        row.type_name,
                        crate::content::moderation::workflow_of(&row.settings),
                    );
                }
            }
        }
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: "(moderation workflows)".to_string(),
                error: format!("failed to read the content types: {e:#}"),
            });
            return;
        }
    }
    if let Some(types) = parsed.get(entity_types::ITEM_TYPE) {
        for pe in types {
            if let ConfigEntity::ItemType(t) = &pe.entity {
                if crate::content::moderation::is_moderated(&t.type_name, &t.settings) {
                    type_workflow.insert(
                        t.type_name.clone(),
                        crate::content::moderation::workflow_of(&t.settings),
                    );
                } else {
                    // The incoming type replaces the stored one: it no
                    // longer depends on any workflow.
                    type_workflow.remove(&t.type_name);
                }
            }
        }
    }

    for (type_name, workflow_id) in &type_workflow {
        if !effective.contains_key(workflow_id) {
            failures.push(ConfigImportFailure {
                filename: format!("item_type.{type_name}"),
                error: format!(
                    "content type '{type_name}' names the moderation workflow '{workflow_id}', \
                     which is neither stored nor in this import"
                ),
            });
        }
    }

    // An arriving type is not given a stored workflow that may not be used.
    // An incoming one has been checked above, and a type already stored is
    // not this import's to refuse.
    if incoming.is_none()
        && let Some(types) = parsed.get(entity_types::ITEM_TYPE)
    {
        for pe in types {
            if let ConfigEntity::ItemType(t) = &pe.entity
                && let Some(workflow_id) = type_workflow.get(&t.type_name)
                && effective.contains_key(workflow_id)
            {
                for problem in
                    crate::content::moderation::stored_problems(stored_value.as_ref(), workflow_id)
                {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!(
                            "content type '{}' cannot use its moderation workflow: {problem}",
                            t.type_name
                        ),
                    });
                }
            }
        }
    }

    // A state an incoming workflow drops that a stored revision still holds,
    // for one of the types that use it.
    let Some((pe, _)) = &incoming else { return };
    let stored: HashMap<String, crate::content::moderation::ModerationWorkflow> =
        crate::content::moderation::all_stored(stored_value.as_ref())
            .into_iter()
            .map(|w| (w.id.clone(), w))
            .collect();
    for (id, new_workflow) in &effective {
        let Some(old_workflow) = stored.get(id) else {
            continue;
        };
        let new_states: HashSet<&str> = new_workflow.states.iter().map(|s| s.id.as_str()).collect();
        let removed: Vec<&str> = old_workflow
            .states
            .iter()
            .map(|s| s.id.as_str())
            .filter(|s| !new_states.contains(s))
            .collect();
        if removed.is_empty() {
            continue;
        }
        let types_using: Vec<String> = type_workflow
            .iter()
            .filter(|(_, w)| *w == id)
            .map(|(t, _)| t.clone())
            .collect();
        if types_using.is_empty() {
            continue;
        }
        for state in removed {
            let count: i64 = match sqlx::query_scalar(
                // The versions of a translation are in the workflow of the
                // original's type.
                "SELECT COUNT(*) FROM item_revision r JOIN item i ON i.id = r.item_id \
                 LEFT JOIN item o ON o.id = i.host_id AND i.kind = $3 \
                 WHERE r.moderation_state = $1 AND COALESCE(o.type, i.type) = ANY($2)",
            )
            .bind(state)
            .bind(&types_using)
            .bind(crate::content::kind::TRANSLATION_KIND)
            .fetch_one(pool)
            .await
            {
                Ok(count) => count,
                Err(e) => {
                    failures.push(ConfigImportFailure {
                        filename: pe.filename.clone(),
                        error: format!(
                            "failed to check stored revisions in state '{state}': {e:#}"
                        ),
                    });
                    continue;
                }
            };
            if count > 0 {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: format!(
                        "workflow '{id}' drops state '{state}', which {count} stored revision(s) \
                         of a type using it still hold"
                    ),
                });
            }
        }
    }
}

/// Refuse an `item` file that would move an item where the workflow of its
/// type does not let it go, before anything is written: `--dry-run` says so
/// too, and a refused item does not leave the ones before it imported. The
/// save asks again, on the row it has locked.
///
/// Judged by the type and the workflows as the import set leaves them.
async fn validate_moderated_items(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    use crate::content::moderation;
    let Some(items) = parsed.get(entity_types::ITEM).filter(|i| !i.is_empty()) else {
        return;
    };
    let incoming_value = parsed
        .get(entity_types::VARIABLE)
        .into_iter()
        .flatten()
        .find_map(|pe| match &pe.entity {
            ConfigEntity::Variable { key, value } if key == moderation::WORKFLOWS_KEY => {
                Some(value.clone())
            }
            _ => None,
        });
    let read = async {
        let value = match incoming_value {
            Some(value) => Some(value),
            None => crate::models::SiteConfig::get(pool, moderation::WORKFLOWS_KEY).await?,
        };
        let mut settings: HashMap<String, serde_json::Value> = ItemType::list(pool)
            .await?
            .into_iter()
            .map(|t| (t.type_name, t.settings))
            .collect();
        for pe in parsed.get(entity_types::ITEM_TYPE).into_iter().flatten() {
            if let ConfigEntity::ItemType(t) = &pe.entity {
                settings.insert(t.type_name.clone(), t.settings.clone());
            }
        }
        anyhow::Ok((value, settings))
    };
    let (value, settings) = match read.await {
        Ok(read) => read,
        Err(e) => {
            failures.push(ConfigImportFailure {
                filename: "(moderation workflows)".to_string(),
                error: format!("failed to read what moderates the items: {e:#}"),
            });
            return;
        }
    };
    let workflows: HashMap<&str, _> = settings
        .iter()
        .filter(|(name, settings)| moderation::is_moderated(name, settings))
        .map(|(name, settings)| {
            let id = moderation::workflow_of(settings);
            (name.as_str(), moderation::find_stored(value.as_ref(), &id))
        })
        .collect();
    if workflows.is_empty() {
        return;
    }
    for pe in items {
        let ConfigEntity::Item(item) = &pe.entity else {
            continue;
        };
        let refusal = super::direct::item_refusal(pool, item, |name| workflows.get(name).cloned());
        let error = match refusal.await {
            Ok(None) => continue,
            Ok(Some(refusal)) => refusal,
            Err(e) => format!("failed to check the item's moderation: {e:#}"),
        };
        failures.push(ConfigImportFailure {
            filename: pe.filename.clone(),
            error,
        });
    }
}

/// Reject a role file that names a permission the kernel cannot account for.
///
/// A permission is a bare string in `role_permissions`, so a typo is not a
/// constraint violation: it is a grant that silently never matches anything the
/// code checks. Since `config import` is now how a role gets its permissions, that
/// typo has to be caught here or not at all.
///
/// Valid means one of two things:
///
/// - a permission the kernel defines ([`crate::models::role::KERNEL_PERMISSIONS`]);
/// - a permission a plugin declared through `tap_perm`, which the kernel
///   dispatches at boot and stores in `plugin_permission`. This is the case that
///   makes a plugin's permission nameable in a config file at all, and it is why
///   the declarations are written to the database rather than kept in memory:
///   `config import` runs in its own process with a pool and no `AppState`;
/// - a permission some role in this database already holds. Kept for a site
///   whose plugin is currently disabled, so it declares nothing while its grants
///   remain: this is what lets an export of such a site re-import, and it is also
///   why the seeded `authenticated user` role, which holds `view own profile`,
///   does not trip this.
///
/// The message says which of the two likely causes it is, because "unknown
/// permission" on its own does not tell an operator whether to fix a typo or
/// enable a plugin.
async fn validate_role_permissions(
    pool: &PgPool,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let Some(roles) = parsed.get(entity_types::ROLE) else {
        return;
    };
    if roles.iter().all(|pe| pe.role_permissions.is_none()) {
        return;
    }

    // Without every source, a plugin's permission would be rejected as
    // unknown. Failing the import is the safe answer: silently narrowing what
    // counts as valid would revoke grants the file meant to keep.
    let mut known = match known_permissions(pool).await {
        Ok(known) => known,
        Err(error) => {
            failures.push(ConfigImportFailure {
                filename: "(role permissions)".to_string(),
                error,
            });
            return;
        }
    };

    // And for every vote kind.
    if let Some(kinds) = parsed.get(entity_types::VOTE_KIND) {
        for pe in kinds {
            if let ConfigEntity::VoteKind(kind) = &pe.entity {
                known.insert(kind.vote_permission());
                known.insert(kind.results_permission());
            }
        }
    }

    // And for every text format the same set creates.
    if let Some(formats) = parsed.get(entity_types::TEXT_FORMAT) {
        for pe in formats {
            if let ConfigEntity::TextFormat(format) = &pe.entity {
                known.extend(format.permission());
            }
        }
    }
    // And for a `moderation.workflows` variable this same import carries.
    extend_with_incoming_moderation_permissions(&mut known, parsed);

    // And the derived permissions of every content type the same import
    // creates, so a role may be granted it in the import that adds the type.
    if let Some(types) = parsed.get(entity_types::ITEM_TYPE) {
        for pe in types {
            if let ConfigEntity::ItemType(item_type) = &pe.entity {
                known.extend(crate::content::type_permissions::names_for_type(
                    &item_type.type_name,
                ));
            }
        }
    }

    for pe in roles {
        let Some(permissions) = pe.role_permissions.as_ref() else {
            continue;
        };
        for permission in permissions {
            if permission.trim().is_empty() {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: "permission name must not be empty".to_string(),
                });
                continue;
            }
            if let Err(e) = crate::models::role::refuse_retired(permission) {
                failures.push(ConfigImportFailure {
                    filename: pe.filename.clone(),
                    error: e.to_string(),
                });
                continue;
            }
            if known.contains(permission) {
                continue;
            }
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error: format!(
                    "unknown permission '{permission}': it is not one the kernel defines and no \
                     role in this database holds it. The likely cause is a plugin that declares \
                     it not being enabled yet, since the kernel cannot enumerate a plugin's \
                     permissions; otherwise it is a typo."
                ),
            });
        }
    }
}

/// A menu link's `parent_id` for a link in this import set.
fn menu_link_of(pe: &ParsedEntity) -> Option<&MenuLink> {
    match &pe.entity {
        ConfigEntity::MenuLink(link) => Some(link),
        _ => None,
    }
}

/// Resolve every menu link's declared parent, and refuse a parent chain that
/// loops and a parent on another stage.
///
/// Without this, a missing parent surfaces as a refusal partway
/// through the save pass, reported against whichever file happened to be saved
/// first, and a loop or a parent on another stage as one refusal of the whole
/// group by the `item_menu_link_stage` trigger, naming a link and no file.
///
/// The tree checked is the one the import leaves: a link in the set as its file
/// has it, any other as it is stored. A chain that leaves the set is followed
/// through the stored links, since one of those may hang under a link the set
/// moves (B400f).
async fn validate_menu_link_parents(
    storage: &dyn ConfigStorage,
    parsed: &BTreeMap<String, Vec<ParsedEntity>>,
    failures: &mut Vec<ConfigImportFailure>,
) {
    let Some(links) = parsed.get(entity_types::MENU_LINK) else {
        return;
    };

    // Each link's parent and stage: the set's now, the stored ones as they are
    // come to, `None` for a link that is nowhere.
    let mut tree: HashMap<Uuid, Option<(Option<Uuid>, Uuid)>> = links
        .iter()
        .filter_map(menu_link_of)
        .map(|link| (link.id, Some((link.parent_id, link.stage_id))))
        .collect();

    for pe in links {
        let Some(link) = menu_link_of(pe) else {
            continue;
        };
        let Some(parent_id) = link.parent_id else {
            continue;
        };
        let mut fail = |error: String| {
            failures.push(ConfigImportFailure {
                filename: pe.filename.clone(),
                error,
            });
        };

        if parent_id == link.id {
            fail("menu link references itself as parent".to_string());
            continue;
        }

        // Walk up. Coming to a link twice means the chain loops.
        let mut seen: HashSet<Uuid> = HashSet::from([link.id]);
        let mut cursor = Some(parent_id);
        while let Some(id) = cursor {
            if !seen.insert(id) {
                fail(format!(
                    "menu link {} is its own ancestor or under one that is: the parent chain \
                     forms a cycle",
                    link.id
                ));
                break;
            }
            if let std::collections::hash_map::Entry::Vacant(unread) = tree.entry(id) {
                match storage.load(entity_types::MENU_LINK, &id.to_string()).await {
                    Ok(Some(ConfigEntity::MenuLink(stored))) => {
                        unread.insert(Some((stored.parent_id, stored.stage_id)));
                    }
                    Ok(_) => {
                        unread.insert(None);
                    }
                    Err(e) => {
                        fail(format!("failed to verify parent menu link {id}: {e:#}"));
                        break;
                    }
                }
            }
            let Some((above, stage)) = tree.get(&id).copied().flatten() else {
                fail(format!(
                    "parent menu link {id} not found in import set or database"
                ));
                break;
            };
            if id == parent_id && !crate::models::menu_link::may_hang_under(link.stage_id, stage) {
                fail(format!(
                    "parent menu link {id} is on another stage: a parent must be on Live or on \
                     the link's own stage"
                ));
                break;
            }
            cursor = above;
        }
    }
}

/// Order a menu-link import group so that a link's parent is always saved first.
///
/// A link whose parent is not in the set is ready immediately: validation has
/// already established that such a parent is an existing row.
///
/// Cycles are rejected during validation, so this always makes progress. It
/// still emits whatever is left if it ever does not: an ordering helper that can
/// spin is worse than one that hands the database an order it rejects with a
/// message.
/// `plugin_status` entities ordered so each plugin comes after the plugins
/// it depends on (`dependencies_of`, from its manifest), names otherwise in
/// file order. A dependency cycle, which no plugin can be enabled through,
/// keeps file order for the plugins in it.
fn order_plugins_dependencies_first<F>(
    entities: &[ParsedEntity],
    dependencies_of: F,
) -> Vec<&ParsedEntity>
where
    F: Fn(&str) -> Vec<String>,
{
    let names: Vec<String> = entities.iter().map(|pe| pe.entity.id()).collect();
    let mut placed = HashSet::new();
    let mut ordered = Vec::with_capacity(entities.len());
    while ordered.len() < entities.len() {
        let before = ordered.len();
        for (pe, name) in entities.iter().zip(&names) {
            if placed.contains(name) {
                continue;
            }
            let waiting = dependencies_of(name)
                .iter()
                .any(|dep| dep != name && names.contains(dep) && !placed.contains(dep));
            if !waiting {
                placed.insert(name.clone());
                ordered.push(pe);
            }
        }
        if ordered.len() == before {
            // A cycle: the rest in file order.
            for (pe, name) in entities.iter().zip(&names) {
                if placed.insert(name.clone()) {
                    ordered.push(pe);
                }
            }
        }
    }
    ordered
}

/// The items of a set with the media items first (BG15 part 2a), in the set's
/// order otherwise: a media item claims the file its source field holds before
/// an item that uses the file is saved, which would otherwise give the file a
/// new media item of its own (`content::media::adopt_files`). The media types
/// are read once; a failure to read them keeps the set's order.
async fn order_media_items_first<'a>(
    pool: &sqlx::PgPool,
    entities: &'a [ParsedEntity],
) -> Vec<&'a ParsedEntity> {
    let media_types: Vec<String> =
        sqlx::query_scalar("SELECT type FROM item_types_of($1) WHERE kind = $2")
            .bind(crate::tenant_scope::write_tenant())
            .bind(crate::content::kind::MEDIA_KIND)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
    let is_media = |pe: &ParsedEntity| matches!(&pe.entity, ConfigEntity::Item(item) if media_types.contains(&item.item_type));
    let (media, rest): (Vec<&ParsedEntity>, Vec<&ParsedEntity>) =
        entities.iter().partition(|pe| is_media(pe));
    media.into_iter().chain(rest).collect()
}

fn order_menu_links_parents_first(entities: &[ParsedEntity]) -> Vec<&ParsedEntity> {
    let in_set: HashSet<Uuid> = entities
        .iter()
        .filter_map(menu_link_of)
        .map(|link| link.id)
        .collect();

    let mut ordered: Vec<&ParsedEntity> = Vec::with_capacity(entities.len());
    let mut saved: HashSet<Uuid> = HashSet::new();
    let mut pending: Vec<&ParsedEntity> = entities.iter().collect();

    while !pending.is_empty() {
        let mut progressed = false;
        let mut still_pending: Vec<&ParsedEntity> = Vec::with_capacity(pending.len());

        for pe in pending {
            let ready = match menu_link_of(pe) {
                Some(link) => match link.parent_id {
                    Some(parent) => !in_set.contains(&parent) || saved.contains(&parent),
                    None => true,
                },
                // Not a menu link: nothing to order it against.
                None => true,
            };

            if ready {
                if let Some(link) = menu_link_of(pe) {
                    saved.insert(link.id);
                }
                ordered.push(pe);
                progressed = true;
            } else {
                still_pending.push(pe);
            }
        }

        if !progressed {
            ordered.extend(still_pending);
            break;
        }
        pending = still_pending;
    }

    ordered
}

/// A parsed entity with metadata from its source file.
struct ParsedEntity {
    filename: String,
    entity: ConfigEntity,
    tag_parents: Vec<Uuid>,
    /// A tag's `fields`, `None` when its file has no such key.
    tag_fields: Option<serde_json::Map<String, serde_json::Value>>,
    /// A category's `tag_type`, `None` when its file has no such key.
    category_tag_type: Option<String>,
    /// A role's declared permissions. `None` when the file omits the key, which
    /// means "leave this role's grants alone" rather than "revoke them all".
    role_permissions: Option<Vec<String>>,
}

/// Read all `.yml` files from a directory and validate/parse them.
///
/// Returns entities grouped by type, sorted by filename within each group
/// for deterministic ordering.
///
/// The two output channels are deliberately different in kind:
///
/// - `failures` collects anything that means a recognized config file cannot be
///   applied — an unreadable file, invalid YAML, or content that does not match
///   its entity type's schema. These abort the import in [`import_config`].
/// - `warnings` collects advisory observations that do not stop the import: a
///   file the config set does not claim (unrecognized prefix, symlink,
///   oversized), a filename whose ID disagrees with its content, or a duplicate
///   entity ID.
async fn read_and_validate_files(
    dir: &Path,
    plugin_tables: &[String],
    warnings: &mut Vec<String>,
    failures: &mut Vec<ConfigImportFailure>,
) -> Result<BTreeMap<String, Vec<ParsedEntity>>> {
    read_and_validate_files_within(
        dir,
        plugin_tables,
        warnings,
        failures,
        DEFAULT_UPLOAD_MAX_FILE_SIZE,
        &mut 0,
    )
    .await
}

/// [`read_and_validate_files`], holding a file entity's bytes to `upload_ceiling`
/// (the process's `UPLOAD_MAX_FILE_SIZE`).
async fn read_and_validate_files_within(
    dir: &Path,
    plugin_tables: &[String],
    warnings: &mut Vec<String>,
    failures: &mut Vec<ConfigImportFailure>,
    upload_ceiling: u64,
    skipped: &mut usize,
) -> Result<BTreeMap<String, Vec<ParsedEntity>>> {
    let mut grouped: BTreeMap<String, Vec<ParsedEntity>> = BTreeMap::new();

    let mut entries = tokio::fs::read_dir(dir)
        .await
        .with_context(|| format!("failed to read directory {}", dir.display()))?;

    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();

        let Some(os_name) = path.file_name() else {
            continue;
        };
        let filename = match os_name.to_str() {
            Some(n) if !n.starts_with('.') && (n.ends_with(".yml") || n.ends_with(".yaml")) => {
                n.to_string()
            }
            Some(_) => continue, // non-matching filename, silently skip
            None => {
                warnings.push(format!(
                    "skipping file with non-UTF-8 name: {}",
                    path.display()
                ));
                continue;
            }
        };

        // Skip symlinks to prevent reading files outside the config directory
        let metadata = match tokio::fs::symlink_metadata(&path).await {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("failed to read metadata for {filename}: {e}"));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            warnings.push(format!("skipping symlink: {filename}"));
            continue;
        }

        // Reject excessively large files to prevent unbounded memory allocation
        if metadata.len() > MAX_CONFIG_FILE_SIZE {
            warnings.push(format!(
                "skipping {filename}: file size {} bytes exceeds limit of {} bytes",
                metadata.len(),
                MAX_CONFIG_FILE_SIZE
            ));
            continue;
        }

        let Some((entity_type, filename_id)) = parse_config_filename(&filename, plugin_tables)
        else {
            warnings.push(format!("skipping unrecognized file: {filename}"));
            continue;
        };
        let entity_type = entity_type.to_string();
        let filename_id = filename_id.to_string();
        // Into one site, a network only type is skipped unread: no file of
        // it, well formed or not, stops the site's own files.
        if crate::tenant_scope::site_host_tenant().is_some()
            && let Some(reason) = super::site::network_only(&entity_type)
        {
            warnings.push(format!("skipped {filename}: {reason}"));
            *skipped += 1;
            continue;
        }

        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename,
                    error: format!("failed to read: {e}"),
                });
                continue;
            }
        };

        let parsed = if plugin_tables.contains(&entity_type) {
            deserialize_plugin_row(&entity_type, &filename_id, &content)
        } else {
            deserialize_entity(&entity_type, &content)
        };
        let mut parsed = match parsed {
            Ok(result) => result,
            Err(e) => {
                failures.push(ConfigImportFailure {
                    filename,
                    error: format!("{e:#}"),
                });
                continue;
            }
        };

        // A file entity's bytes are read and validated now, with the rest of
        // the set, so a bad file fails the import before anything is written.
        if let ConfigEntity::File(file) = &mut parsed.entity {
            match read_file_bytes(dir, file, upload_ceiling).await {
                Ok(data) => file.data = Some(data),
                Err(e) => {
                    failures.push(ConfigImportFailure {
                        filename,
                        error: format!("{e:#}"),
                    });
                    continue;
                }
            }
        }

        if let ConfigEntity::Variable { key, .. } = &parsed.entity
            && RUNTIME_STATE_KEYS.contains(&key.as_str())
        {
            warnings.push(format!(
                "{filename}: ignored, '{key}' is runtime state rather than configuration"
            ));
            continue;
        }

        // Validate filename-content ID consistency
        let content_id = parsed.entity.id();
        if content_id != filename_id {
            warnings.push(format!(
                "{filename}: filename ID '{filename_id}' does not match content ID '{content_id}'"
            ));
        }

        grouped.entry(entity_type).or_default().push(ParsedEntity {
            filename,
            entity: parsed.entity,
            tag_parents: parsed.tag_parents,
            tag_fields: parsed.tag_fields,
            category_tag_type: parsed.category_tag_type,
            role_permissions: parsed.role_permissions,
        });
    }

    // Sort each group by filename for deterministic ordering, then deduplicate
    for (entity_type, entities) in grouped.iter_mut() {
        entities.sort_by(|a, b| a.filename.cmp(&b.filename));

        // Detect duplicate entities (same content ID within a type group)
        let all = std::mem::take(entities);
        let mut seen_ids: HashSet<String> = HashSet::new();
        for pe in all {
            let id = pe.entity.id();
            if seen_ids.insert(id.clone()) {
                entities.push(pe);
            } else {
                warnings.push(format!(
                    "{}: duplicate {} entity with ID '{id}' (skipped)",
                    pe.filename, entity_type
                ));
            }
        }
    }

    Ok(grouped)
}

/// Read a file entity's bytes from its `path` inside the config set `dir`, and
/// validate them as an upload would be ([`FileService::validate_file`]).
///
/// The path must be relative and name only ordinary components (no `..`, no
/// root, no `.`), and once symlinks are resolved it must still lie inside
/// `dir`. The size is checked before anything is read.
async fn read_file_bytes(
    dir: &Path,
    file: &super::ConfigFile,
    upload_ceiling: u64,
) -> Result<Vec<u8>> {
    let rel = file.bytes_path();
    let rel_path = Path::new(&rel);
    if rel_path.is_absolute()
        || !rel_path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        anyhow::bail!("file path '{rel}' must be relative and stay inside the config directory");
    }
    let root = tokio::fs::canonicalize(dir)
        .await
        .with_context(|| format!("failed to resolve {}", dir.display()))?;
    let resolved = tokio::fs::canonicalize(dir.join(rel_path))
        .await
        .with_context(|| format!("file bytes not found at '{rel}'"))?;
    if !resolved.starts_with(&root) {
        anyhow::bail!("file path '{rel}' leads outside the config directory");
    }
    let metadata = tokio::fs::metadata(&resolved)
        .await
        .with_context(|| format!("failed to read '{rel}'"))?;
    if !metadata.is_file() {
        anyhow::bail!("file path '{rel}' is not a file");
    }
    if metadata.len() > upload_ceiling {
        anyhow::bail!(
            "'{rel}' is {} bytes, over the {} limit",
            metadata.len(),
            format_size(upload_ceiling)
        );
    }
    let data = tokio::fs::read(&resolved)
        .await
        .with_context(|| format!("failed to read '{rel}'"))?;
    FileService::validate_file(&file.filename, &file.filemime, &data)
        .with_context(|| format!("'{rel}' is not a valid {}", file.filemime))?;
    Ok(data)
}

/// Deserialize YAML content into a ConfigEntity based on entity type.
///
/// Returns the parsed entity and any tag parent UUIDs (empty for non-tag types).
/// One config file's contents: the entity, plus what its file carries that the
/// entity struct does not.
///
/// A tuple was fine while the only such thing was a tag's parents. A role's
/// permissions are a second, so it is a struct with a name on each field.
#[derive(Debug)]
struct ParsedFile {
    entity: ConfigEntity,
    /// A tag's `parents`.
    tag_parents: Vec<Uuid>,
    /// A tag's `fields`, `None` when the file has no such key.
    tag_fields: Option<serde_json::Map<String, serde_json::Value>>,
    /// A category's `tag_type`, `None` when the file has no such key.
    category_tag_type: Option<String>,
    /// A role's `permissions`; `None` when the file omits the key.
    role_permissions: Option<Vec<String>>,
}

impl ParsedFile {
    /// An entity whose file carries nothing beyond the entity itself.
    fn plain(entity: ConfigEntity) -> Self {
        Self {
            entity,
            tag_parents: Vec::new(),
            tag_fields: None,
            category_tag_type: None,
            role_permissions: None,
        }
    }
}

/// One row of a plugin config table. The id is the file name's: the primary
/// key's columns are known only to the database, whose table may not exist
/// until the import enables the plugin.
fn deserialize_plugin_row(table: &str, id: &str, content: &str) -> Result<ParsedFile> {
    let value: serde_json::Value =
        serde_yml::from_str(content).with_context(|| format!("invalid {table} YAML"))?;
    let serde_json::Value::Object(mut row) = value else {
        anyhow::bail!("a {table} file must be a map of column to value");
    };
    // The kernel's own table (BG15w): stored as its other writers store it.
    if table == "redirect" {
        crate::services::redirect::complete_config_row(&mut row)
            .with_context(|| format!("invalid {table} file {id}"))?;
    }
    Ok(ParsedFile::plain(ConfigEntity::PluginRow(PluginRow {
        table: table.to_string(),
        id: id.to_string(),
        row,
    })))
}

fn deserialize_entity(entity_type: &str, content: &str) -> Result<ParsedFile> {
    match entity_type {
        entity_types::VARIABLE => {
            let var: VarYaml = serde_yml::from_str(content).context("invalid variable YAML")?;
            if var.key.is_empty() {
                anyhow::bail!("variable key must not be empty");
            }
            Ok(ParsedFile::plain(ConfigEntity::Variable {
                key: var.key,
                value: var.value,
            }))
        }
        entity_types::ITEM_TYPE => {
            let item_type: ItemType =
                serde_yml::from_str(content).context("invalid item_type YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::ItemType(item_type)))
        }
        entity_types::CATEGORY => {
            let export: CategoryExport =
                serde_yml::from_str(content).context("invalid category YAML")?;
            let category = export.category;
            if let Err(problem) = crate::content::owned_vocabulary::check_owner(
                category.owner_type.as_deref(),
                category.owner_id.as_deref(),
            ) {
                anyhow::bail!("category {}: {problem}", category.id);
            }
            Ok(ParsedFile {
                category_tag_type: export.tag_type,
                ..ParsedFile::plain(ConfigEntity::Category(category))
            })
        }
        entity_types::TAG => {
            let export: TagExport = serde_yml::from_str(content).context("invalid tag YAML")?;
            Ok(ParsedFile {
                entity: ConfigEntity::Tag(export.tag),
                tag_parents: export.parents,
                tag_fields: export.fields,
                category_tag_type: None,
                role_permissions: None,
            })
        }
        entity_types::SEARCH_FIELD_CONFIG => {
            let sfc: SearchFieldConfig =
                serde_yml::from_str(content).context("invalid search_field_config YAML")?;
            if let Some(problem) = crate::search::weights::problem(&sfc) {
                anyhow::bail!("invalid search_field_config: {problem}");
            }
            Ok(ParsedFile::plain(ConfigEntity::SearchFieldConfig(sfc)))
        }
        entity_types::LANGUAGE => {
            let lang: Language = serde_yml::from_str(content).context("invalid language YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::Language(lang)))
        }
        entity_types::GATHER_QUERY => {
            let export: GatherQueryExport =
                serde_yml::from_str(content).context("invalid gather_query YAML")?;
            if export.query_id.is_empty() {
                anyhow::bail!("gather_query query_id must not be empty");
            }
            let definition = serde_json::from_value(export.definition)
                .context("invalid gather_query definition")?;
            let display =
                serde_json::from_value(export.display).context("invalid gather_query display")?;
            let query = GatherQuery {
                query_id: export.query_id,
                label: export.label,
                description: export.description,
                definition,
                display,
                plugin: export.plugin,
                created: 0,
                changed: 0,
            };
            for route in &query.display.routes {
                if route.path.is_empty() || !route.path.starts_with('/') {
                    anyhow::bail!(
                        "gather query '{}' has invalid route path '{}': must start with '/'",
                        query.query_id,
                        route.path,
                    );
                }
            }
            Ok(ParsedFile::plain(ConfigEntity::GatherQuery(Box::new(
                query,
            ))))
        }
        entity_types::URL_ALIAS => {
            let alias: UrlAlias = serde_yml::from_str(content).context("invalid url_alias YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::UrlAlias(alias)))
        }
        entity_types::ITEM => {
            let item: super::ConfigItem =
                serde_yml::from_str(content).context("invalid item YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::Item(item)))
        }
        entity_types::ITEM_TRANSLATION => {
            let translation: super::ConfigItemTranslation =
                serde_yml::from_str(content).context("invalid item_translation YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::ItemTranslation(
                translation,
            )))
        }
        entity_types::ROLE => {
            let export: RoleExport = serde_yml::from_str(content).context("invalid role YAML")?;
            Ok(ParsedFile {
                entity: ConfigEntity::Role(export.role),
                tag_parents: Vec::new(),
                tag_fields: None,
                category_tag_type: None,
                role_permissions: export.permissions,
            })
        }
        entity_types::STAGE => {
            let stage: Stage = serde_yml::from_str(content).context("invalid stage YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::Stage(stage)))
        }
        entity_types::TILE => {
            let tile: Tile = serde_yml::from_str(content).context("invalid tile YAML")?;
            // The tile form's rule, so an import cannot store a count the form
            // would refuse.
            if tile.tile_type == "gather_query" {
                crate::models::tile::gather_tile_items(&tile.config)
                    .map_err(|message| anyhow::anyhow!("invalid tile config: {message}"))?;
            }
            crate::models::tile::tile_title_heading(&tile.config)
                .map_err(|message| anyhow::anyhow!("invalid tile config: {message}"))?;
            if tile.tile_type == "language_switcher" {
                crate::models::tile::switcher_languages(&tile.config)
                    .map_err(|message| anyhow::anyhow!("invalid tile config: {message}"))?;
            }
            if tile.tile_type == "section_menu" {
                crate::models::tile::section_menu_settings(&tile.config)
                    .map_err(|message| anyhow::anyhow!("invalid tile config: {message}"))?;
            }
            crate::models::tile_store::rules_of(&tile.visibility, None)
                .map_err(|why| anyhow::anyhow!("invalid tile visibility: {why}"))?;
            Ok(ParsedFile::plain(ConfigEntity::Tile(tile)))
        }
        entity_types::LENS => {
            let lens: super::ConfigLens =
                serde_yml::from_str(content).context("invalid lens YAML")?;
            // Checked against the type's fields when it is saved, since the
            // type may arrive in the same set; the name is checked here. A
            // name that is not a kernel lens adds one (a site builder's).
            if !crate::display::lens::is_lens_name(&lens.lens) {
                anyhow::bail!(
                    "invalid lens.{}.{}: '{}' is not a lens name",
                    lens.item_type,
                    lens.lens,
                    lens.lens
                );
            }
            Ok(ParsedFile::plain(ConfigEntity::Lens(lens)))
        }
        entity_types::VOTE_KIND => {
            let kind: crate::votes::VoteKind =
                serde_yml::from_str(content).context("invalid vote_kind YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::VoteKind(kind)))
        }
        entity_types::MENU => {
            let menu: Menu = serde_yml::from_str(content).context("invalid menu YAML")?;
            // What the table takes, asked before anything is written.
            use crate::services::menu_edit::{LABEL_MAX, NAME_MAX};
            let fits =
                |text: &str, max: usize| !text.trim().is_empty() && text.chars().count() <= max;
            if !fits(&menu.name, NAME_MAX) || !fits(&menu.label, LABEL_MAX) || menu.max_depth < 1 {
                anyhow::bail!(
                    "a menu needs a name of at most {NAME_MAX} characters, a label of at most \
                     {LABEL_MAX} and a max_depth of at least 1"
                );
            }
            crate::menu::entries::check(&menu.settings).map_err(|why| anyhow::anyhow!(why))?;
            Ok(ParsedFile::plain(ConfigEntity::Menu(menu)))
        }
        entity_types::MENU_LINK => {
            let mut link: MenuLink =
                serde_yml::from_str(content).context("invalid menu_link YAML")?;
            // The rule the menu screens and tools have, so no file stores an
            // address they would refuse.
            link.path = crate::menu::link_path::validate(&link.path)
                .map_err(|why| anyhow::anyhow!("menu link '{}': {why}", link.title))?;
            Ok(ParsedFile::plain(ConfigEntity::MenuLink(link)))
        }
        entity_types::TEXT_FORMAT => {
            let format: crate::content::text_format::TextFormat =
                serde_yml::from_str(content).context("invalid text_format YAML")?;
            // The admin form's rules, so an import cannot store a format the
            // form would refuse. A site's own rules are checked once the set is narrowed to what
            // the site holds (`narrow_to_site`), so a network format the site
            // inherits as the file says passes here.
            crate::tenant_scope::as_network(|| text_format_problem(&format))?;
            Ok(ParsedFile::plain(ConfigEntity::TextFormat(format)))
        }
        entity_types::FILE => {
            let file: super::ConfigFile =
                serde_yml::from_str(content).context("invalid file YAML")?;
            Ok(ParsedFile::plain(ConfigEntity::File(file)))
        }
        entity_types::PLUGIN_STATUS => {
            let status: super::ConfigPluginStatus =
                serde_yml::from_str(content).context("invalid plugin_status YAML")?;
            if status.name.is_empty() {
                anyhow::bail!("plugin_status name must not be empty");
            }
            Ok(ParsedFile::plain(ConfigEntity::PluginStatus(status)))
        }
        _ => anyhow::bail!("unknown entity type: {entity_type}"),
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    use std::ops::Deref;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::config_storage::{ConfigFilter, PluginConfigSet};

    /// A remapped id is replaced wherever a string holds it, and one used as
    /// an object key is refused.
    #[test]
    fn rewrite_json_replaces_ids_inside_strings_and_refuses_keys() {
        let (old, new, other) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let table = HashMap::from([(old, new)]);
        for (input, expected) in [
            (json!(old.to_string()), Some(json!(new.to_string()))),
            (
                json!({"path": format!("/item/{old}"), "ids": [old.to_string()]}),
                Some(json!({"path": format!("/item/{new}"), "ids": [new.to_string()]})),
            ),
            (
                json!(format!(
                    "<a href=\"/item/{old}\">a</a> {}",
                    old.to_string().to_uppercase()
                )),
                Some(json!(format!("<a href=\"/item/{new}\">a</a> {new}"))),
            ),
            (
                json!(old.simple().to_string()),
                Some(json!(new.simple().to_string())),
            ),
            (json!(other.to_string()), Some(json!(other.to_string()))),
            (json!({ old.to_string(): 1 }), None),
        ] {
            let mut value = input.clone();
            let outcome = rewrite_json(&mut value, &table);
            match expected {
                Some(expected) => assert!(outcome.is_ok() && value == expected, "{input}"),
                None => assert!(outcome.is_err(), "{input}"),
            }
        }
    }

    /// A tag copied into a site names the site's copies in its added fields
    /// too, as in its parents and its id, so no field of it is left pointing
    /// at another site's item or file.
    #[test]
    fn rewrite_ids_rewrites_a_tags_added_fields() {
        let (tag, item, file, parent) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        let copy = |id: Uuid| Uuid::new_v5(&Uuid::nil(), id.as_bytes());
        let table: HashMap<Uuid, Uuid> = [tag, item, file, parent]
            .into_iter()
            .map(|id| (id, copy(id)))
            .collect();
        let mut fields = serde_json::Map::new();
        fields.insert(
            "field_related".into(),
            json!({ "target_id": item.to_string() }),
        );
        fields.insert("field_media".into(), json!([file.to_string()]));
        fields.insert("field_link".into(), json!(format!("/item/{item}")));
        let mut pe = ParsedEntity {
            filename: format!("tag.{tag}.yml"),
            entity: ConfigEntity::Tag(Tag {
                id: tag,
                category_id: "topics".to_string(),
                label: "Rust".to_string(),
                description: None,
                slug: Some("rust".to_string()),
                weight: 0,
                created: 1,
                changed: 1,
            }),
            tag_parents: vec![parent],
            tag_fields: Some(fields),
            category_tag_type: None,
            role_permissions: None,
        };
        rewrite_ids(&mut pe, &table).expect("the rewrite");
        assert_eq!(pe.entity.as_tag().map(|t| t.id), Some(copy(tag)));
        assert_eq!(pe.tag_parents, vec![copy(parent)]);
        let fields = pe.tag_fields.expect("the fields");
        assert_eq!(
            fields["field_related"],
            json!({ "target_id": copy(item).to_string() })
        );
        assert_eq!(fields["field_media"], json!([copy(file).to_string()]));
        assert_eq!(fields["field_link"], json!(format!("/item/{}", copy(item))));
    }

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// RAII guard for test directories. Automatically removes the directory
    /// on drop, guaranteeing cleanup even if the test panics.
    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("trovato_test_{name}_{n}_{}", std::process::id()));
            // Remove leftovers from a previous run, if any
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Deref for TestDir {
        type Target = std::path::Path;
        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TestDir {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // ── Filename parsing ───────────────────────────────────────────

    #[test]
    fn parse_config_filename_item_type() {
        let result = parse_config_filename("item_type.blog.yml", &[]);
        assert_eq!(result, Some(("item_type", "blog")));
    }

    #[test]
    fn parse_config_filename_tag_uuid() {
        let result = parse_config_filename("tag.019483a7-b1c2-7def-8012-abcdef123456.yml", &[]);
        assert_eq!(
            result,
            Some(("tag", "019483a7-b1c2-7def-8012-abcdef123456"))
        );
    }

    #[test]
    fn parse_config_filename_variable() {
        let result = parse_config_filename("variable.site_name.yml", &[]);
        assert_eq!(result, Some(("variable", "site_name")));
    }

    #[test]
    fn parse_config_filename_search_field_config() {
        let result = parse_config_filename(
            "search_field_config.019483a7-b1c2-7def-8012-abcdef789012.yml",
            &[],
        );
        assert_eq!(
            result,
            Some((
                "search_field_config",
                "019483a7-b1c2-7def-8012-abcdef789012"
            ))
        );
    }

    #[test]
    fn parse_config_filename_bad_no_dot() {
        assert_eq!(parse_config_filename("bad-filename.yml", &[]), None);
    }

    #[test]
    fn parse_config_filename_unknown_type() {
        assert_eq!(parse_config_filename("unknown_type.foo.yml", &[]), None);
    }

    #[test]
    fn parse_config_filename_yaml_extension() {
        assert_eq!(
            parse_config_filename("item_type.blog.yaml", &[]),
            Some(("item_type", "blog"))
        );
    }

    #[test]
    fn parse_config_filename_no_extension() {
        assert_eq!(parse_config_filename("item_type.blog.json", &[]), None);
    }

    #[test]
    fn parse_config_filename_empty_id() {
        assert_eq!(parse_config_filename("item_type..yml", &[]), None);
    }

    // ── Filename generation ────────────────────────────────────────

    #[test]
    fn entity_filename_generation() {
        assert_eq!(entity_filename("item_type", "blog"), "item_type.blog.yml");
        assert_eq!(
            entity_filename("variable", "site_name"),
            "variable.site_name.yml"
        );
        assert_eq!(
            entity_filename("tag", "019483a7-b1c2-7def-8012-abcdef123456"),
            "tag.019483a7-b1c2-7def-8012-abcdef123456.yml"
        );
    }

    // ── Entity ID validation ──────────────────────────────────────

    #[test]
    fn validate_entity_id_rejects_path_separators() {
        assert!(validate_entity_id_for_filename("../../etc/passwd").is_err());
        assert!(validate_entity_id_for_filename("foo/bar").is_err());
        assert!(validate_entity_id_for_filename("foo\\bar").is_err());
        assert!(validate_entity_id_for_filename("foo\0bar").is_err());
        assert!(validate_entity_id_for_filename("a..b").is_err());
        assert!(validate_entity_id_for_filename("").is_err());
    }

    #[test]
    fn validate_entity_id_rejects_windows_invalid_chars() {
        assert!(validate_entity_id_for_filename("foo:bar").is_err());
        assert!(validate_entity_id_for_filename("foo*bar").is_err());
        assert!(validate_entity_id_for_filename("foo?bar").is_err());
        assert!(validate_entity_id_for_filename("foo\"bar").is_err());
        assert!(validate_entity_id_for_filename("foo<bar").is_err());
        assert!(validate_entity_id_for_filename("foo>bar").is_err());
        assert!(validate_entity_id_for_filename("foo|bar").is_err());
    }

    #[test]
    fn validate_entity_id_rejects_leading_trailing_dots() {
        assert!(validate_entity_id_for_filename(".hidden").is_err());
        assert!(validate_entity_id_for_filename("trailing.").is_err());
        assert!(validate_entity_id_for_filename(".").is_err());
    }

    #[test]
    fn validate_entity_id_rejects_leading_trailing_whitespace() {
        assert!(validate_entity_id_for_filename(" leading").is_err());
        assert!(validate_entity_id_for_filename("trailing ").is_err());
        assert!(validate_entity_id_for_filename("\ttab").is_err());
        assert!(validate_entity_id_for_filename(" ").is_err());
    }

    #[test]
    fn validate_entity_id_accepts_safe_ids() {
        assert!(validate_entity_id_for_filename("blog").is_ok());
        assert!(validate_entity_id_for_filename("site_name").is_ok());
        assert!(validate_entity_id_for_filename("smtp.host").is_ok()); // dots OK, just not ".."
        assert!(validate_entity_id_for_filename("019483a7-b1c2-7def-8012-abcdef123456").is_ok());
    }

    // ── YAML round-trip tests ──────────────────────────────────────

    #[test]
    fn item_type_yaml_round_trip() {
        let item_type = ItemType {
            kind: "content".to_string(),
            type_name: "blog".to_string(),
            label: "Blog Post".to_string(),
            description: Some("A blog article".to_string()),
            has_title: true,
            title_label: Some("Title".to_string()),
            plugin: "trovato_blog".to_string(),
            settings: serde_json::json!({"fields": []}),
        };

        let yaml = serde_yml::to_string(&item_type).unwrap();
        // ItemType uses #[serde(rename = "type")] on type_name
        assert!(
            yaml.contains("type: blog"),
            "Expected 'type: blog' in:\n{yaml}"
        );
        assert!(
            !yaml.contains("type_name"),
            "Should not contain type_name in:\n{yaml}"
        );

        let parsed: ItemType = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.type_name, "blog");
        assert_eq!(parsed.label, "Blog Post");
        assert_eq!(parsed.description, Some("A blog article".to_string()));
        assert!(parsed.has_title);
    }

    /// B207: a field's "Filterable and sortable" choice lives in its
    /// `settings.filterable`, so export and import carry it with the type.
    #[test]
    fn item_type_yaml_keeps_the_filterable_setting() {
        let item_type = ItemType {
            kind: "content".to_string(),
            type_name: "event".to_string(),
            label: "Event".to_string(),
            description: None,
            has_title: true,
            title_label: None,
            plugin: "core".to_string(),
            settings: serde_json::json!({"fields": [
                {"field_name": "city", "field_type": "Text", "label": "City",
                 "settings": {"filterable": true}},
                {"field_name": "notes", "field_type": "TextLong", "label": "Notes",
                 "settings": {"filterable": false}},
            ]}),
        };

        let yaml = serde_yml::to_string(&item_type).unwrap();
        assert!(yaml.contains("filterable: true"), "{yaml}");
        let parsed = deserialize_entity("item_type", &yaml).unwrap();
        let it = parsed.entity.as_item_type().expect("item type");
        assert_eq!(it.settings["fields"][0]["settings"]["filterable"], true);
        assert_eq!(it.settings["fields"][1]["settings"]["filterable"], false);
    }

    #[test]
    fn category_yaml_round_trip() {
        let category = Category {
            id: "topics".to_string(),
            label: "Topics".to_string(),
            description: Some("Content topics".to_string()),
            hierarchy: 1,
            weight: 0,
            owner_type: None,
            owner_id: None,
        };

        let yaml = serde_yml::to_string(&category).unwrap();
        let parsed: Category = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.id, "topics");
        assert_eq!(parsed.label, "Topics");
        assert_eq!(parsed.hierarchy, 1);
    }

    #[test]
    fn tag_export_yaml_round_trip_with_parents() {
        let tag = Tag {
            id: Uuid::parse_str("019483a7-b1c2-7def-8012-abcdef123456").unwrap(),
            category_id: "topics".to_string(),
            label: "Rust".to_string(),
            description: Some("Rust programming language".to_string()),
            slug: Some("rust".to_string()),
            weight: 0,
            created: 1708000000,
            changed: 1708000000,
        };
        let parent_id = Uuid::parse_str("019483a7-b1c2-7def-8012-aaa111111111").unwrap();

        let export = TagExport {
            tag: tag.clone(),
            parents: vec![parent_id],
            fields: None,
        };

        let yaml = serde_yml::to_string(&export).unwrap();
        assert!(yaml.contains("parents:"), "Expected parents in:\n{yaml}");
        assert!(
            yaml.contains("aaa111111111"),
            "Expected parent UUID in:\n{yaml}"
        );

        let parsed: TagExport = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.tag.id, tag.id);
        assert_eq!(parsed.tag.label, "Rust");
        assert_eq!(parsed.parents.len(), 1);
        assert_eq!(parsed.parents[0], parent_id);
    }

    #[test]
    fn tag_export_yaml_carries_added_fields_only_when_given() {
        let tag = Tag {
            id: Uuid::parse_str("019483a7-b1c2-7def-8012-abcdef123456").unwrap(),
            category_id: "topics".to_string(),
            label: "Rust".to_string(),
            description: None,
            slug: Some("rust".to_string()),
            weight: 0,
            created: 1708000000,
            changed: 1708000000,
        };
        let mut warnings = Vec::new();
        let plain = serialize_tag_entity(&tag, Vec::new(), None, &mut warnings).unwrap();
        assert!(!plain.contains("fields"), "{plain}");
        let parsed: TagExport = serde_yml::from_str(&plain).unwrap();
        assert!(
            parsed.fields.is_none(),
            "a file without the key says nothing"
        );

        let mut fields = serde_json::Map::new();
        fields.insert("field_colour".to_string(), serde_json::json!("teal"));
        let with =
            serialize_tag_entity(&tag, Vec::new(), Some(fields.clone()), &mut warnings).unwrap();
        assert!(with.contains("fields:\n  field_colour: teal"), "{with}");
        let parsed: TagExport = serde_yml::from_str(&with).unwrap();
        assert_eq!(parsed.fields, Some(fields));
        assert_eq!(parsed.tag.label, "Rust");
        assert!(warnings.is_empty());
    }

    #[test]
    fn tag_export_yaml_round_trip_no_parents() {
        let tag = Tag {
            id: Uuid::parse_str("019483a7-b1c2-7def-8012-abcdef123456").unwrap(),
            category_id: "topics".to_string(),
            label: "Rust".to_string(),
            description: None,
            slug: None,
            weight: 0,
            created: 1708000000,
            changed: 1708000000,
        };

        let export = TagExport {
            tag,
            parents: vec![],
            fields: None,
        };

        let yaml = serde_yml::to_string(&export).unwrap();
        // parents should be omitted when empty (skip_serializing_if)
        assert!(
            !yaml.contains("parents"),
            "Empty parents should be omitted:\n{yaml}"
        );

        let parsed: TagExport = serde_yml::from_str(&yaml).unwrap();
        assert!(parsed.parents.is_empty());
    }

    #[test]
    fn search_field_config_yaml_round_trip() {
        let sfc = SearchFieldConfig {
            id: Uuid::parse_str("019483a7-b1c2-7def-8012-abcdef789012").unwrap(),
            bundle: "blog".to_string(),
            field_name: "body".to_string(),
            weight: "A".to_string(),
        };

        let yaml = serde_yml::to_string(&sfc).unwrap();
        let parsed: SearchFieldConfig = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.id, sfc.id);
        assert_eq!(parsed.bundle, "blog");
        assert_eq!(parsed.field_name, "body");
        assert_eq!(parsed.weight, "A");
    }

    #[test]
    fn language_yaml_round_trip() {
        let lang = Language {
            id: "en".to_string(),
            label: "English".to_string(),
            weight: 0,
            is_default: true,
            direction: "ltr".to_string(),
        };

        let yaml = serde_yml::to_string(&lang).unwrap();
        assert!(yaml.contains("id: en"), "Expected 'id: en' in:\n{yaml}");

        let parsed: Language = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.id, "en");
        assert_eq!(parsed.label, "English");
        assert!(parsed.is_default);
        assert_eq!(parsed.direction, "ltr");
    }

    #[test]
    fn variable_yaml_round_trip() {
        let var = VarYaml {
            key: "site_name".to_string(),
            value: serde_json::json!("My Site"),
        };

        let yaml = serde_yml::to_string(&var).unwrap();
        assert!(yaml.contains("key: site_name"), "Expected key in:\n{yaml}");

        let parsed: VarYaml = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.key, "site_name");
        assert_eq!(parsed.value, serde_json::json!("My Site"));
    }

    // ── Ordering / constraint tests ────────────────────────────────

    #[test]
    fn import_order_matches_dependency_constraints() {
        let pos = |name: &str| ENTITY_TYPE_ORDER.iter().position(|&t| t == name).unwrap();

        // Languages must come before item_types (no FK, but logical ordering)
        assert!(
            pos(entity_types::LANGUAGE) < pos(entity_types::ITEM_TYPE),
            "languages must be imported before item_types"
        );

        // Categories must come before tags (FK constraint)
        assert!(
            pos(entity_types::CATEGORY) < pos(entity_types::TAG),
            "categories must be imported before tags"
        );

        // Item types must come before search field configs (bundle reference)
        assert!(
            pos(entity_types::ITEM_TYPE) < pos(entity_types::SEARCH_FIELD_CONFIG),
            "item_types must be imported before search_field_configs"
        );

        // Plugin status first: enabling a plugin runs migrations that may seed
        // kernel config the set then overrides.
        assert_eq!(pos(entity_types::PLUGIN_STATUS), 0);
    }

    #[test]
    fn parse_config_filename_knows_declared_plugin_tables() {
        let tables = vec!["redirect".to_string()];
        assert_eq!(
            parse_config_filename("redirect.0193a5b0-7000-7000-8000-000000000001.yml", &tables),
            Some(("redirect", "0193a5b0-7000-7000-8000-000000000001"))
        );
        assert_eq!(parse_config_filename("redirect.x.yml", &[]), None);
    }

    /// A redirect row of a set exported before sources lost their trailing
    /// slash, and before the table had its later columns, is read as the
    /// kernel stores a redirect now: the source without its slash, and each
    /// missing column at its default, so it replaces a stored row's values.
    #[test]
    fn an_old_redirect_row_is_read_in_the_stored_form() {
        let parsed = deserialize_plugin_row(
            "redirect",
            "0193a5b0-7000-7000-8000-000000000001",
            "id: 0193a5b0-7000-7000-8000-000000000001\nsource: /old/?b=2&a=1\n\
             destination: /new\nstatus_code: 301\nlanguage: ''\ncreated: 0\n",
        )
        .expect("parse the row");
        let ConfigEntity::PluginRow(row) = parsed.entity else {
            panic!("a plugin row");
        };
        assert_eq!(row.row["source"], json!("/old?a=1&b=2"));
        assert_eq!(row.row["match_kind"], json!(0));
        assert_eq!(row.row["weight"], json!(0));
        assert_eq!(row.row["target_item_id"], serde_json::Value::Null);
        assert_eq!(row.row["origin"], json!(0));

        let kept = deserialize_plugin_row(
            "redirect",
            "0193a5b0-7000-7000-8000-000000000002",
            "source: /p\ndestination: ''\nweight: 4\nmatch_kind: 1\n\
             target_item_id: 0193a5b0-7000-7000-8000-0000000000ff\n",
        )
        .expect("parse the row");
        let ConfigEntity::PluginRow(row) = kept.entity else {
            panic!("a plugin row");
        };
        assert_eq!(
            (&row.row["weight"], &row.row["match_kind"]),
            (&json!(4), &json!(1)),
            "a value the file names is kept"
        );
        assert_eq!(
            row.row["target_item_id"],
            json!("0193a5b0-7000-7000-8000-0000000000ff")
        );
        assert!(
            deserialize_plugin_row("redirect", "x", "source: /old#top\n").is_err(),
            "a fragment is refused, as every writer refuses it"
        );
    }

    #[tokio::test]
    async fn runtime_state_variables_are_ignored_on_import() {
        let dir = TestDir::new("runtime_state");
        std::fs::write(
            dir.join("variable.installed.yml"),
            "key: installed\nvalue: true\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("variable.site_name.yml"),
            "key: site_name\nvalue: Example\n",
        )
        .unwrap();
        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();
        assert!(failures.is_empty());
        let keys: Vec<String> = parsed[entity_types::VARIABLE]
            .iter()
            .map(|pe| pe.entity.id())
            .collect();
        assert_eq!(keys, vec!["site_name".to_string()]);
        assert!(
            warnings.iter().any(|w| w.contains("runtime state")),
            "ignoring a file must say so: {warnings:?}"
        );
    }

    #[test]
    fn entity_type_order_covers_all_known_types() {
        // Ensures ENTITY_TYPE_ORDER stays in sync with entity_types constants.
        let expected: HashSet<&str> = [
            entity_types::PLUGIN_STATUS,
            entity_types::VARIABLE,
            entity_types::LANGUAGE,
            entity_types::ITEM_TYPE,
            entity_types::CATEGORY,
            entity_types::TAG,
            entity_types::SEARCH_FIELD_CONFIG,
            entity_types::GATHER_QUERY,
            entity_types::URL_ALIAS,
            entity_types::ITEM,
            entity_types::ITEM_TRANSLATION,
            entity_types::FILE,
            entity_types::ROLE,
            entity_types::STAGE,
            entity_types::TILE,
            entity_types::MENU,
            entity_types::MENU_LINK,
            entity_types::TEXT_FORMAT,
            entity_types::LENS,
            entity_types::VOTE_KIND,
        ]
        .into_iter()
        .collect();

        let actual: HashSet<&str> = ENTITY_TYPE_ORDER.iter().copied().collect();

        assert_eq!(
            expected, actual,
            "ENTITY_TYPE_ORDER must contain exactly all entity_types constants"
        );
    }

    // ── Deserialization tests ──────────────────────────────────────

    #[test]
    fn deserialize_entity_variable() {
        let yaml = "key: site_name\nvalue: My Site\n";
        let parsed = deserialize_entity("variable", yaml).unwrap();
        let (entity, tag_parents) = (parsed.entity, parsed.tag_parents);
        assert_eq!(entity.entity_type(), "variable");
        assert_eq!(entity.id(), "site_name");
        assert!(tag_parents.is_empty());
    }

    #[test]
    fn deserialize_entity_item_type() {
        let yaml = r#"
type: blog
label: Blog Post
description: A blog article
has_title: true
title_label: Title
plugin: trovato_blog
settings: {}
"#;
        let parsed = deserialize_entity("item_type", yaml).unwrap();
        let (entity, tag_parents) = (parsed.entity, parsed.tag_parents);
        assert_eq!(entity.entity_type(), "item_type");
        assert_eq!(entity.id(), "blog");
        assert!(tag_parents.is_empty());
    }

    #[test]
    fn deserialize_entity_tag_with_parents() {
        let yaml = r#"
id: "019483a7-b1c2-7def-8012-abcdef123456"
category_id: topics
label: Rust
description: Rust programming language
weight: 0
created: 1708000000
changed: 1708000000
parents:
  - "019483a7-b1c2-7def-8012-aaa111111111"
"#;
        let parsed = deserialize_entity("tag", yaml).unwrap();
        let (entity, tag_parents) = (parsed.entity, parsed.tag_parents);
        assert_eq!(entity.entity_type(), "tag");

        assert_eq!(tag_parents.len(), 1);
        assert_eq!(
            tag_parents[0],
            Uuid::parse_str("019483a7-b1c2-7def-8012-aaa111111111").unwrap()
        );
    }

    #[test]
    fn deserialize_entity_language() {
        let yaml = "id: fr\nlabel: French\nweight: 1\nis_default: false\ndirection: ltr\n";
        let parsed = deserialize_entity("language", yaml).unwrap();
        let (entity, tag_parents) = (parsed.entity, parsed.tag_parents);
        assert_eq!(entity.entity_type(), "language");
        assert_eq!(entity.id(), "fr");
        assert!(tag_parents.is_empty());
    }

    #[test]
    fn deserialize_entity_rejects_empty_variable_key() {
        let yaml = "key: \"\"\nvalue: test\n";
        let result = deserialize_entity("variable", yaml);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("empty"),
            "expected 'empty' in error: {err_msg}"
        );
    }

    #[test]
    fn deserialize_entity_unknown_type() {
        let result = deserialize_entity("bogus", "key: val\n");
        assert!(result.is_err());
    }

    /// A real config file off disk deserializes into a content type with its
    /// field definitions intact.
    ///
    /// This read `docs/tutorial/config/item_type.conference.yml` until the
    /// content model that file described moved to the Ritrovo repository
    /// (`demo/config/`, jeremyandrews/ritrovo#11). A compile-time `include_str!`
    /// of a file another project owns is a build that breaks when they rename a
    /// field, so it reads the kernel's own fixture now. A16 deleted the tutorial's
    /// copy.
    #[test]
    fn fixture_workshop_yaml_deserializes() {
        let yaml = include_str!("../../tests/fixtures/config-set/item_type.workshop.yml");
        let parsed = deserialize_entity("item_type", yaml).unwrap();
        let (entity, tag_parents) = (parsed.entity, parsed.tag_parents);
        assert_eq!(entity.entity_type(), "item_type");
        assert_eq!(entity.id(), "workshop");
        assert!(tag_parents.is_empty());

        let it = entity.as_item_type().expect("expected ItemType variant");
        assert_eq!(it.label, "Workshop");
        assert!(it.has_title);
        assert_eq!(it.title_label.as_deref(), Some("Workshop Name"));
        assert_eq!(it.plugin, "core");

        let fields: Vec<trovato_sdk::types::FieldDefinition> = it
            .settings
            .get("fields")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .expect("settings.fields should deserialize");

        assert_eq!(fields.len(), 4, "expected 4 fields, got {}", fields.len());

        let field = |name: &str| {
            fields
                .iter()
                .find(|f| f.field_name == name)
                .unwrap_or_else(|| panic!("{name} missing"))
                .clone()
        };

        // `required: true` is carried, and its absence defaults to false rather
        // than failing to parse.
        let starts_on = field("field_starts_on");
        assert!(starts_on.required, "field_starts_on should be required");
        let summary = field("field_summary");
        assert!(!summary.required, "field_summary should not be required");

        // One variant of each YAML shape: a tagged variant with a payload, and
        // three unit variants.
        assert!(matches!(
            summary.field_type,
            trovato_sdk::types::FieldType::Text { .. }
        ));
        assert!(matches!(
            starts_on.field_type,
            trovato_sdk::types::FieldType::Date
        ));
        assert!(matches!(
            field("field_remote").field_type,
            trovato_sdk::types::FieldType::Boolean
        ));
        assert!(matches!(
            field("field_notes").field_type,
            trovato_sdk::types::FieldType::Blocks
        ));
    }

    #[test]
    fn gather_query_access_permission_survives_export_and_import() {
        let query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": "ng_device_list",
            "label": "Devices",
            "description": null,
            "definition": {
                "record_type": "ng_device_state",
                "access": { "permission": "view network devices" }
            },
            "display": {},
            "plugin": "netgrasp"
        }))
        .unwrap();

        let mut warnings = Vec::new();
        let yaml = serialize_entity(&ConfigEntity::GatherQuery(Box::new(query)), &mut warnings)
            .expect("a gather query exports");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(yaml.contains("view network devices"), "exported:\n{yaml}");

        let ConfigEntity::GatherQuery(imported) =
            deserialize_entity("gather_query", &yaml).unwrap().entity
        else {
            panic!("a gather_query file imports as a gather query");
        };
        assert_eq!(
            imported.required_permission(),
            Some("view network devices"),
            "the permission came back from:\n{yaml}"
        );
    }

    /// B664: a feed's full text choice is written by `trovato config export`
    /// and read back by import, both ways, and a file without it reads as
    /// the full text.
    #[test]
    fn a_feeds_full_text_choice_survives_export_and_import() {
        for (stored, read) in [(Some(true), true), (Some(false), false), (None, true)] {
            let mut feed = serde_json::json!({ "path": "/rss/b664.xml" });
            if let Some(full) = stored {
                feed["full_content"] = serde_json::json!(full);
            }
            let query: GatherQuery = serde_json::from_value(serde_json::json!({
                "query_id": "b664_feed",
                "label": "Feed",
                "description": null,
                "definition": {},
                "display": { "feed": feed },
                "plugin": "core"
            }))
            .unwrap();
            let mut warnings = Vec::new();
            let yaml = serialize_entity(&ConfigEntity::GatherQuery(Box::new(query)), &mut warnings)
                .expect("a gather query exports");
            assert!(
                yaml.contains(&format!("full_content: {read}")),
                "{stored:?} exported:\n{yaml}"
            );
            let ConfigEntity::GatherQuery(imported) =
                deserialize_entity("gather_query", &yaml).unwrap().entity
            else {
                panic!("a gather_query file imports as a gather query");
            };
            assert_eq!(
                imported.display.feed.map(|f| f.full_content),
                Some(read),
                "{stored:?} from:\n{yaml}"
            );
        }
        // A file written before the setting was always exported.
        let old = "query_id: b664_old\nlabel: Old\ndefinition: {}\ndisplay:\n  feed:\n    path: /rss/old.xml\nplugin: core\n";
        let ConfigEntity::GatherQuery(imported) =
            deserialize_entity("gather_query", old).unwrap().entity
        else {
            panic!("a gather_query file imports as a gather query");
        };
        assert!(imported.display.feed.unwrap().full_content);
    }

    // ── Serialize helper tests ─────────────────────────────────────

    #[test]
    fn serialize_entity_item_type_records_warning_not_panic() {
        // serialize_entity should never panic; it records warnings.
        let entity = ConfigEntity::ItemType(ItemType {
            kind: "content".to_string(),
            type_name: "blog".to_string(),
            label: "Blog".to_string(),
            description: None,
            has_title: true,
            title_label: None,
            plugin: "trovato_blog".to_string(),
            settings: serde_json::json!({}),
        });

        let mut warnings = Vec::new();
        let yaml = serialize_entity(&entity, &mut warnings);
        assert!(yaml.is_some());
        assert!(warnings.is_empty());
    }

    #[test]
    fn serialize_entity_tag_returns_warning_not_panic() {
        let tag = Tag {
            id: Uuid::parse_str("019483a7-b1c2-7def-8012-abcdef123456").unwrap(),
            category_id: "topics".to_string(),
            label: "Rust".to_string(),
            description: None,
            slug: None,
            weight: 0,
            created: 1708000000,
            changed: 1708000000,
        };
        let entity = ConfigEntity::Tag(tag);

        let mut warnings = Vec::new();
        let yaml = serialize_entity(&entity, &mut warnings);
        assert!(yaml.is_none());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("serialize_tag_entity"));
    }

    #[test]
    fn serialize_tag_entity_with_parents() {
        let tag = Tag {
            id: Uuid::parse_str("019483a7-b1c2-7def-8012-abcdef123456").unwrap(),
            category_id: "topics".to_string(),
            label: "Rust".to_string(),
            description: None,
            slug: None,
            weight: 0,
            created: 1708000000,
            changed: 1708000000,
        };
        let parent_id = Uuid::parse_str("019483a7-b1c2-7def-8012-aaa111111111").unwrap();

        let mut warnings = Vec::new();
        let yaml = serialize_tag_entity(&tag, vec![parent_id], None, &mut warnings).unwrap();
        assert!(yaml.contains("parents:"));
        assert!(yaml.contains("aaa111111111"));
        assert!(warnings.is_empty());
    }

    // ── Filesystem round-trip tests ────────────────────────────────
    //
    // NOTE: Integration tests for the full export_config/import_config flow
    // require a database and are covered in the integration test suite.

    #[tokio::test]
    async fn filesystem_round_trip_parse_written_files() {
        let dir = TestDir::new("roundtrip");

        // Write config files
        let item_type_yaml = "type: blog\nlabel: Blog\ndescription: null\nhas_title: true\ntitle_label: null\nplugin: trovato_blog\nsettings: {}\n";
        let variable_yaml = "key: site_name\nvalue: My Site\n";
        let category_yaml =
            "id: topics\nlabel: Topics\ndescription: null\nhierarchy: 0\nweight: 0\n";
        let language_yaml = "id: en\nlabel: English\nweight: 0\nis_default: true\ndirection: ltr\n";

        tokio::fs::write(dir.join("item_type.blog.yml"), item_type_yaml)
            .await
            .unwrap();
        tokio::fs::write(dir.join("variable.site_name.yml"), variable_yaml)
            .await
            .unwrap();
        tokio::fs::write(dir.join("category.topics.yml"), category_yaml)
            .await
            .unwrap();
        tokio::fs::write(dir.join("language.en.yml"), language_yaml)
            .await
            .unwrap();
        // Non-yml file should be ignored
        tokio::fs::write(dir.join("README.md"), "ignore me")
            .await
            .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(parsed.get("item_type").unwrap().len(), 1);
        assert_eq!(parsed.get("variable").unwrap().len(), 1);
        assert_eq!(parsed.get("category").unwrap().len(), 1);
        assert_eq!(parsed.get("language").unwrap().len(), 1);

        let it = &parsed["item_type"][0];
        assert_eq!(it.entity.id(), "blog");
        assert_eq!(it.filename, "item_type.blog.yml");
    }

    #[tokio::test]
    async fn filesystem_skips_dotfiles() {
        let dir = TestDir::new("dotfiles");

        // Dotfile matching config pattern should be silently skipped (no warning)
        let yaml = "key: site_name\nvalue: My Site\n";
        tokio::fs::write(dir.join(".variable.site_name.yml"), yaml)
            .await
            .unwrap();
        // Normal file should be parsed
        tokio::fs::write(dir.join("variable.site_name.yml"), yaml)
            .await
            .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(parsed.get("variable").unwrap().len(), 1);
    }

    #[tokio::test]
    async fn filesystem_accepts_yaml_extension() {
        let dir = TestDir::new("yaml_ext");

        let yaml = "key: site_name\nvalue: My Site\n";
        tokio::fs::write(dir.join("variable.site_name.yaml"), yaml)
            .await
            .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(parsed.get("variable").unwrap().len(), 1);
    }

    #[tokio::test]
    async fn filesystem_warns_on_id_mismatch() {
        let dir = TestDir::new("mismatch");

        // Filename says "blog" but content says "page"
        let yaml = "type: page\nlabel: Page\ndescription: null\nhas_title: true\ntitle_label: null\nplugin: core\nsettings: {}\n";
        tokio::fs::write(dir.join("item_type.blog.yml"), yaml)
            .await
            .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        // Entity should still be parsed (non-fatal)
        assert_eq!(parsed.get("item_type").unwrap().len(), 1);
        // But a warning should be emitted about the mismatch
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("does not match"),
            "expected mismatch warning, got: {}",
            warnings[0]
        );
    }

    /// Malformed YAML is a failure, not a warning. A warning is something an
    /// operator can miss; this is a file that will not be applied.
    #[tokio::test]
    async fn filesystem_fails_on_bad_yaml() {
        let dir = TestDir::new("badyaml");

        tokio::fs::write(dir.join("variable.broken.yml"), "not: [valid: yaml: {}")
            .await
            .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        assert!(!parsed.contains_key("variable") || parsed["variable"].is_empty());
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(failures.len(), 1, "expected one failure: {failures:?}");
        assert_eq!(failures[0].filename, "variable.broken.yml");
    }

    /// A file that is valid YAML but does not match its entity type's schema is
    /// the same class of failure as malformed YAML: it cannot be applied. This is
    /// what every stage, role, tile and menu link in the tutorial config set hit.
    #[tokio::test]
    async fn filesystem_fails_on_schema_mismatch() {
        let dir = TestDir::new("schema_mismatch");

        // Valid YAML, but Stage requires `id` and `machine_name`.
        tokio::fs::write(
            dir.join("stage.incoming.yml"),
            "label: Incoming\nvisibility: internal\nis_default: false\nweight: 0\n",
        )
        .await
        .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        assert!(!parsed.contains_key("stage") || parsed["stage"].is_empty());
        assert_eq!(failures.len(), 1, "expected one failure: {failures:?}");
        assert_eq!(failures[0].filename, "stage.incoming.yml");
        assert!(
            failures[0].error.contains("missing field"),
            "failure should name the missing field, got: {}",
            failures[0].error
        );
    }

    #[tokio::test]
    async fn clean_stale_removes_only_stale_config_files() {
        let dir = TestDir::new("clean_stale");

        // Stale config file (not in keep set)
        tokio::fs::write(dir.join("item_type.old.yml"), "stale")
            .await
            .unwrap();
        // Freshly written config file (in keep set)
        tokio::fs::write(dir.join("variable.site_name.yml"), "fresh")
            .await
            .unwrap();
        // Non-config file (should not be touched)
        tokio::fs::write(dir.join("README.md"), "keep me")
            .await
            .unwrap();
        // Non-config yml file (unrecognized prefix, should not be touched)
        tokio::fs::write(dir.join("notes.yml"), "keep me too")
            .await
            .unwrap();

        let keep: HashSet<String> = ["variable.site_name.yml".to_string()].into_iter().collect();
        let mut warnings = Vec::new();
        clean_stale_yml_files(&dir, &keep, &[], &mut warnings)
            .await
            .unwrap();

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert!(
            !dir.join("item_type.old.yml").exists(),
            "stale config file should be removed"
        );
        assert!(
            dir.join("variable.site_name.yml").exists(),
            "fresh config file should be kept"
        );
        assert!(
            dir.join("README.md").exists(),
            "non-yml file should be kept"
        );
        assert!(
            dir.join("notes.yml").exists(),
            "non-config yml should be kept"
        );
    }

    #[tokio::test]
    async fn filesystem_deduplicates_entities_by_content_id() {
        let dir = TestDir::new("dedup");

        // Two files with different names but same content ID
        let yaml = "type: blog\nlabel: Blog\ndescription: null\nhas_title: true\ntitle_label: null\nplugin: trovato_blog\nsettings: {}\n";
        tokio::fs::write(dir.join("item_type.blog.yml"), yaml)
            .await
            .unwrap();
        // Filename says "other" but content ID is "blog" — same entity
        tokio::fs::write(dir.join("item_type.other.yml"), yaml)
            .await
            .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        // Only one entity should survive deduplication
        assert_eq!(parsed.get("item_type").unwrap().len(), 1);
        // Should have mismatch warning for "other" file + duplicate warning
        let has_dup_warning = warnings.iter().any(|w| w.contains("duplicate"));
        assert!(
            has_dup_warning,
            "expected duplicate warning, got: {warnings:?}"
        );
    }

    #[tokio::test]
    async fn filesystem_results_are_sorted_by_filename() {
        let dir = TestDir::new("sorted");

        // Create files that would be unsorted by filesystem enumeration
        tokio::fs::write(
            dir.join("variable.zzz_last.yml"),
            "key: zzz_last\nvalue: z\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            dir.join("variable.aaa_first.yml"),
            "key: aaa_first\nvalue: a\n",
        )
        .await
        .unwrap();

        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let parsed = read_and_validate_files(&dir, &[], &mut warnings, &mut failures)
            .await
            .unwrap();

        let vars = parsed.get("variable").unwrap();
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[0].filename, "variable.aaa_first.yml");
        assert_eq!(vars[1].filename, "variable.zzz_last.yml");
    }

    fn plugin_status(name: &str) -> ParsedEntity {
        ParsedEntity {
            filename: format!("plugin_status.{name}.yml"),
            entity: ConfigEntity::PluginStatus(super::super::ConfigPluginStatus {
                name: name.to_string(),
                enabled: true,
            }),
            tag_parents: Vec::new(),
            tag_fields: None,
            category_tag_type: None,
            role_permissions: None,
        }
    }

    /// A plugin is enabled after the plugins it depends on, whatever its file
    /// sorts as: `trovato_config_translation` depends on `trovato_locale`.
    #[test]
    fn plugin_statuses_are_saved_dependencies_first() {
        let entities = vec![
            plugin_status("trovato_config_translation"),
            plugin_status("trovato_locale"),
            plugin_status("unrelated"),
        ];
        let ordered = order_plugins_dependencies_first(&entities, |name| match name {
            "trovato_config_translation" => vec!["trovato_locale".to_string()],
            _ => Vec::new(),
        });
        let names: Vec<String> = ordered.iter().map(|pe| pe.entity.id()).collect();
        assert_eq!(
            names,
            ["trovato_locale", "unrelated", "trovato_config_translation"]
        );
    }

    /// A cycle keeps file order rather than dropping a plugin.
    #[test]
    fn a_dependency_cycle_keeps_every_plugin_in_file_order() {
        let entities = vec![plugin_status("a"), plugin_status("b")];
        let ordered = order_plugins_dependencies_first(&entities, |name| match name {
            "a" => vec!["b".to_string()],
            _ => vec!["a".to_string()],
        });
        let names: Vec<String> = ordered.iter().map(|pe| pe.entity.id()).collect();
        assert_eq!(names, ["a", "b"]);
    }

    /// A storage of one plugin table, counting each time it is read whole:
    /// what a load of one row costs as much as a list does.
    struct OneTable {
        plugins: PluginConfigSet,
        rows: Vec<PluginRow>,
        reads: AtomicU64,
    }

    impl OneTable {
        fn read(&self) -> Vec<ConfigEntity> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.rows
                .iter()
                .cloned()
                .map(ConfigEntity::PluginRow)
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl ConfigStorage for OneTable {
        async fn load(&self, _: &str, id: &str) -> Result<Option<ConfigEntity>> {
            Ok(self.read().into_iter().find(|row| row.id() == id))
        }
        async fn list(&self, _: &str, _: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
            Ok(self.read())
        }
        async fn save(&self, _: &ConfigEntity) -> Result<()> {
            unimplemented!()
        }
        async fn delete(&self, _: &str, _: &str) -> Result<bool> {
            unimplemented!()
        }
        fn plugins(&self) -> Option<&PluginConfigSet> {
            Some(&self.plugins)
        }
    }

    /// Leaving out the rows of a plugin's table that are stored already reads
    /// the table once, however many rows the set has, and keeps the changed
    /// and the new ones.
    #[tokio::test]
    async fn unchanged_plugin_rows_are_found_in_one_read_of_their_table() {
        let row = |id: usize, target: &str| PluginRow {
            table: "shortlink".to_string(),
            id: id.to_string(),
            row: serde_json::Map::from_iter([
                ("id".to_string(), json!(id.to_string())),
                ("target".to_string(), json!(target)),
            ]),
        };
        let info = crate::plugin::PluginInfo::parse_str(
            "name = \"shortlinks\"\ndescription = \"t\"\nversion = \"0.1.0\"\n\
             [config]\ntables = [\"shortlink\"]\n",
            Path::new("t.toml"),
        )
        .expect("the manifest parses");
        let storage = OneTable {
            plugins: PluginConfigSet::from_discovered(HashMap::from([(
                info.name.clone(),
                (info, std::path::PathBuf::from("/nowhere")),
            )])),
            rows: (0..50).map(|id| row(id, "/stored")).collect(),
            reads: AtomicU64::new(0),
        };
        let set = (0..49)
            .map(|id| row(id, "/stored"))
            .chain([row(49, "/changed"), row(50, "/new")])
            .map(|row| ParsedEntity {
                filename: format!("shortlink.{}.yml", row.id),
                entity: ConfigEntity::PluginRow(row),
                tag_parents: Vec::new(),
                tag_fields: None,
                category_tag_type: None,
                role_permissions: None,
            })
            .collect();
        let mut parsed = BTreeMap::from([("shortlink".to_string(), set)]);
        let mut result = ConfigOpResult::default();
        // Never connected to: only a tag's parents are read through it.
        let pool = PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").expect("lazy pool");

        drop_unchanged(&storage, &pool, &mut parsed, &mut result)
            .await
            .expect("compare the set");

        let kept: Vec<String> = parsed["shortlink"]
            .iter()
            .map(|pe| pe.entity.id())
            .collect();
        assert_eq!(
            (result.unchanged, kept),
            (49, vec!["49".into(), "50".into()])
        );
        assert_eq!(
            storage.reads.load(Ordering::SeqCst),
            1,
            "one read of the table"
        );
    }
}
