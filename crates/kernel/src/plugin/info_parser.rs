//! Parser for plugin `.info.toml` manifest files.
//!
//! Each plugin has a `{name}.info.toml` file that declares metadata:
//! - name, version, description
//! - dependencies (other plugins that must load first)
//! - taps (which tap functions the plugin implements)

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The longest minimum interval a provider may declare: one hour.
pub const MAX_SLOT_MIN_INTERVAL_MS: u64 = 3_600_000;
use crate::settings_schema::kind::{RawField, check_fields};
use crate::settings_schema::{Constraint, SettingsSchema, Surface};

/// The `[slots]` table of a plugin manifest.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SlotsDecl {
    /// Slot ids the plugin offers to fill, e.g. `["mail.transport"]`.
    #[serde(default)]
    pub provides: Vec<String>,
    /// The least time, in milliseconds, between two calls to this provider on
    /// one server, by slot id (`[slots.min_interval_ms]`). The kernel enforces
    /// it; a provider whose vendor limits its callers declares it here.
    #[serde(default)]
    pub min_interval_ms: HashMap<String, u64>,
    /// What the provider needs handed to it, by slot id (`[slots.input]`):
    /// `"bytes"` or `"hash"`. Only `file.scan` reads it; a provider that says
    /// nothing gets the hash only.
    #[serde(default)]
    pub input: HashMap<String, String>,
}

/// Plugin metadata parsed from `.info.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct PluginInfo {
    /// Plugin machine name (must match directory and file names).
    pub name: String,

    /// Human-readable description.
    pub description: String,

    /// Semantic version, e.g. `"1.2.3"`.
    pub version: String,

    /// Plugin API version compatibility target, e.g. `"1.2"`.
    #[serde(default = "default_api_version")]
    pub api_version: String,

    /// Whether this plugin should be auto-enabled on first install.
    #[serde(default = "default_true")]
    pub default_enabled: bool,

    /// Other plugins this one depends on (loaded first).
    #[serde(default)]
    pub dependencies: Vec<String>,

    /// Tap configuration.
    #[serde(default)]
    pub taps: TapConfig,

    /// Migration configuration.
    #[serde(default)]
    pub migrations: MigrationConfig,

    /// Declared plugin capabilities — the plugin-boundary contract surface
    /// (WASM-1 host interfaces + WASM-2 DB-table allowlist + raw-SQL gate).
    ///
    /// **Enforced (PF-2 / D-2 / D-19).** `None` when the `[capabilities]` table is
    /// absent from the manifest, which now means **deny**: the WASM-1 per-plugin
    /// linker exposes no host interface, and (WASM-2) the derived DB allowlist is
    /// empty with `raw_sql` off. See [`PluginCapabilities`] for the per-field
    /// contract.
    #[serde(default)]
    pub capabilities: Option<PluginCapabilities>,

    /// Lightweight-record type declarations (P11g / D-53).
    ///
    /// Each entry declares one of the plugin's own allowlisted tables as an
    /// **item-like** record type that the kernel then serves through gather,
    /// admin listing/view, the FR-8 field-access seam, and RecordReference
    /// resolution — **without** the full Item machinery (no revision row, no
    /// synchronous embed, no forced kernel ownership). The plugin owns writes to
    /// the table through its existing `db` capability; the kernel owns the read /
    /// gather / access surfaces. See [`RecordTypeDecl`].
    ///
    /// Declarative by design (D-53, rejecting migration-time registration): the
    /// shape is validated at manifest parse and enters the FR-4 1.0 freeze (D-59).
    /// Structural validity is checked here; the cross-check that
    /// [`RecordTypeDecl::table`] falls inside the plugin's effective DB allowlist
    /// (migration-owned ∪ `db_tables`) happens at registry build, where the
    /// derived allowlist is known.
    #[serde(default)]
    pub record_types: Vec<RecordTypeDecl>,

    /// Provider slots this plugin offers to fill (`[slots] provides`, B315).
    /// Offering does nothing by itself: only the operator's setting puts a
    /// plugin in a slot (`docs/design/slots.md`).
    #[serde(default)]
    pub slots: SlotsDecl,

    /// What `config export` and `config import` carry for this plugin
    /// (added by B92 in 0.105.0). See [`PluginConfigDecl`].
    #[serde(default)]
    pub config: PluginConfigDecl,

    /// The kinds of owner this plugin's vocabularies may belong to (added by
    /// B108 in 0.105.0). See [`VocabularyOwnerDecl`].
    #[serde(default)]
    pub vocabulary_owners: Vec<VocabularyOwnerDecl>,

    /// What this plugin's `tap_item_access` reads of an item besides its
    /// metadata (added by B411). See [`AccessDecl`].
    #[serde(default)]
    pub access: AccessDecl,

    /// The item kinds besides content this plugin's item taps hear of, by
    /// name (`item_tap_kinds = ["media"]`; added by BG11 part 5b). With the
    /// key every item payload the plugin gets says its `kind`; without it the
    /// plugin hears of content alone ([`crate::content::item_taps`]). A name
    /// the `item_kind` registry does not hold refuses the plugin when it
    /// loads. Naming a kind never makes the kernel ask `tap_item_access` about
    /// its items.
    #[serde(default)]
    pub item_tap_kinds: Vec<String>,
}

/// The `[access]` table of a plugin manifest: the item fields the plugin's
/// `tap_item_access` reads, per item type (B411).
///
/// ```toml
/// [access]
/// fields = { trip = ["field_audience"], event = ["field_audience", "field_venue"] }
/// ```
///
/// The kernel puts these fields, with their stored values, in the `fields`
/// map of the access input it sends this plugin about an item of that type,
/// and no other field. A type not named gets an empty map. Additive: a
/// manifest without the table declares nothing, as before.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct AccessDecl {
    /// Item type machine name to the field names read for it.
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, Vec<String>>,
}

impl AccessDecl {
    /// The fields declared for `item_type`, empty when none.
    pub fn fields_for(&self, item_type: &str) -> &[String] {
        self.fields.get(item_type).map_or(&[], Vec::as_slice)
    }
}

/// One `[[vocabulary_owners]]` entry of a manifest: a kind of owner (a
/// group, a club, a project) whose vocabularies the plugin creates, and the
/// route under which the kernel serves their term administration.
///
/// ```toml
/// [[vocabulary_owners]]
/// owner_type = "group"
/// label = "Group"
/// path = "/group/{owner}/categories"
/// permission = "administer group categories"   # optional
/// ```
///
/// - `owner_type`: `[a-z][a-z0-9_]*`, at most 64 characters, unique across
///   the enabled plugins. Stored on each owned vocabulary.
/// - `path`: three segments, the middle one `{owner}`; the first may not be
///   one the kernel serves (`/admin`, `/api`, `/user`, …). The kernel mounts
///   the owner's vocabulary list there and the term list and term form below.
/// - `permission`: optional. A user holding it administers the terms of every
///   owner of this type. Per-owner access ("is this user a manager of this
///   group?") is the plugin's `tap_vocabulary_owner_access`, which also
///   resolves the `{owner}` path segment to the owner id.
///
/// Additive: a manifest without the table declares no owners, as before.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct VocabularyOwnerDecl {
    /// The kind of owner, e.g. `group`.
    pub owner_type: String,
    /// What the admin screens call one owner, e.g. `Group`.
    #[serde(default)]
    pub label: String,
    /// The owner route, e.g. `/group/{owner}/categories`.
    pub path: String,
    /// A permission whose holders administer every owner's terms.
    #[serde(default)]
    pub permission: Option<String>,
}

/// The `[config]` table of a manifest: which of the plugin's own tables hold
/// site configuration, as opposed to content or runtime state.
///
/// ```toml
/// [config]
/// tables = ["redirect"]
/// ```
///
/// `config export` writes every row of each named table as
/// `<table>.<primary key>.yml`, after the kernel's own config entities, and
/// `config import` upserts them by primary key in the order declared. A table
/// must be one the plugin's own migrations create; a table holding a log, a
/// queue or anything else that changes while the site runs must not be named.
/// Additive: a manifest without `[config]` declares no tables, as before.
///
/// `secret_columns` (added by B130, plugin API 0.105) names, per table, the
/// columns that hold a secret, a password, a token, a key or a hash of one:
///
/// ```toml
/// [config]
/// tables = ["webhook"]
/// secret_columns = { webhook = ["secret"] }
/// ```
///
/// Export never writes such a column's value: it writes the reference
/// `env:TROVATO_SECRET_<TABLE>_<PK>_<COLUMN>`, or leaves the key out when the
/// value is empty. Import keeps the value a row already holds, or reads the
/// named environment variable, or refuses the row. A column whose name ends in
/// `_hash` stores an Argon2id hash, and its variable holds the plaintext. See
/// `config_storage::plugin_config`. Additive: absent means no secret columns.
#[derive(Debug, Clone, Deserialize)]
pub struct PluginConfigDecl {
    /// The plugin's configuration tables, in import order.
    #[serde(default)]
    pub tables: Vec<String>,
    /// Per config table, the columns that hold a secret.
    #[serde(default)]
    pub secret_columns: std::collections::BTreeMap<String, Vec<String>>,
    /// The settings an operator sets on this plugin's own admin settings
    /// screen, as written: each `[config.settings.<name>]` table, in manifest
    /// order. Read into [`PluginConfigDecl::settings`] by
    /// [`PluginInfo::parse_str`]; see there for the grammar.
    #[serde(default, rename = "settings", deserialize_with = "ordered_settings")]
    #[doc(hidden)]
    pub raw_settings: Vec<RawField>,
    /// Rules between the declared settings, `[[config.settings_constraints]]`.
    #[serde(default)]
    #[doc(hidden)]
    pub settings_constraints: Vec<Constraint>,
    /// A sentence shown above Save on the settings screen, led by
    /// "What this changes:".
    #[serde(default)]
    pub settings_summary: Option<String>,
    /// The declared settings, checked by the shared settings schema on the
    /// plugin surface ([`Surface::PluginSettings`]). Empty for a manifest
    /// that declares none.
    #[serde(skip, default = "empty_settings")]
    pub settings: SettingsSchema,
}

impl Default for PluginConfigDecl {
    fn default() -> Self {
        Self {
            tables: Vec::new(),
            secret_columns: Default::default(),
            raw_settings: Vec::new(),
            settings_constraints: Vec::new(),
            settings_summary: None,
            settings: empty_settings(),
        }
    }
}

/// What a manifest that declares no settings holds.
fn empty_settings() -> SettingsSchema {
    SettingsSchema::default()
}

/// Read a `[config.settings]` table keeping the order it is written in: one
/// [`RawField`] per entry, named by its key.
fn ordered_settings<'de, D>(deserializer: D) -> std::result::Result<Vec<RawField>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Ordered;
    impl<'de> serde::de::Visitor<'de> for Ordered {
        type Value = Vec<RawField>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a table of settings")
        }
        fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut out = Vec::new();
            while let Some((name, mut table)) = map.next_entry::<String, toml::Table>()? {
                if table.contains_key("name") {
                    return Err(serde::de::Error::custom(format!(
                        "setting '{name}': 'name' is the table's own key, not a field"
                    )));
                }
                table.insert("name".into(), toml::Value::String(name.clone()));
                let field = RawField::deserialize(toml::Value::Table(table))
                    .map_err(|e| serde::de::Error::custom(format!("setting '{name}': {e}")))?;
                out.push(field);
            }
            Ok(out)
        }
    }
    deserializer.deserialize_map(Ordered)
}

/// The most settings a plugin may declare outside `advanced`: a longer list
/// is a screen nobody reads, so the rest belong in the advanced group.
pub const MAX_PLAIN_SETTINGS: usize = 12;

impl PluginConfigDecl {
    /// Whether the manifest declares at least one setting.
    pub fn declares_settings(&self) -> bool {
        !self.settings.settings().is_empty()
    }

    /// Check the declared settings through the shared settings schema on the
    /// plugin surface and keep the result in [`Self::settings`]. Every
    /// refusal names the plugin and the setting.
    fn build_settings(&mut self, plugin: &str) -> Result<()> {
        if self.raw_settings.is_empty() {
            if !self.settings_constraints.is_empty() || self.settings_summary.is_some() {
                anyhow::bail!(
                    "plugin '{plugin}': settings_constraints and settings_summary need at least \
                     one [config.settings.<name>] table"
                );
            }
            return Ok(());
        }
        let fields = check_fields(
            std::mem::take(&mut self.raw_settings),
            &[],
            0,
            Surface::PluginSettings,
        )
        .map_err(|e| anyhow::anyhow!("plugin '{plugin}': {e:#}"))?;
        for field in &fields {
            if field.label.as_deref().is_none_or(str::is_empty) {
                anyhow::bail!("plugin '{plugin}': setting '{}' needs a label", field.name);
            }
            if !is_valid_setting_name(&field.name) {
                anyhow::bail!(
                    "plugin '{plugin}': setting '{}' is not a valid name (lowercase letters, \
                     digits and underscores only, at most 64 bytes)",
                    field.name
                );
            }
            // `site_config.key` is VARCHAR(64) and holds the whole
            // `plugin.{plugin}.{setting}`, so the name alone fitting is not enough.
            if format!("plugin.{plugin}.{}", field.name).len() > 64 {
                anyhow::bail!(
                    "plugin '{plugin}': setting '{}' is too long: its stored key \
                     'plugin.{plugin}.{}' may be at most 64 bytes",
                    field.name,
                    field.name
                );
            }
        }
        let plain = fields.iter().filter(|f| !f.advanced).count();
        if plain > MAX_PLAIN_SETTINGS {
            anyhow::bail!(
                "plugin '{plugin}': declares {plain} settings that are not advanced; at most \
                 {MAX_PLAIN_SETTINGS} are allowed, so mark the rest `advanced = true`"
            );
        }
        if let Some(summary) = &self.settings_summary
            && !summary.starts_with("What this changes:")
        {
            anyhow::bail!(
                "plugin '{plugin}': settings_summary must start with \"What this changes:\""
            );
        }
        self.settings = SettingsSchema::new(fields, std::mem::take(&mut self.settings_constraints))
            .map_err(|e| anyhow::anyhow!("plugin '{plugin}': {e}"))?;
        Ok(())
    }
}

/// Whether `name` is a valid `[config.settings]` key: lowercase letters,
/// digits and underscores only, matching the `plugin.{plugin}.{name}`
/// `site_config` key it becomes, and not `op`, the settings form's submit
/// button.
fn is_valid_setting_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "op"
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A lightweight-record type declaration (P11g / D-53) — the manifest surface
/// that enters the FR-4 1.0 contract freeze (D-59, FREEZE-GATING).
///
/// Declares that one plugin-owned, allowlisted table has an **item-like** shape:
/// a UUID primary key, a title column, created/changed timestamps, an optional
/// author column, an optional published flag (absent ⇒ always published), and a
/// **logical-field-name → column-or-JSONB-path** mapping consumed by gather.
///
/// The declaration is purely descriptive: it states *which columns carry which
/// item-like role*, so the kernel's already-parameterized gather `base_table`
/// (delta #2) and shape-agnostic FR-8 decision core (delta #1) can serve the
/// table with no per-plugin code. All identifier fields are validated as safe
/// SQL identifiers (or, for [`Self::fields`] values, safe dotted JSONB paths) at
/// manifest parse so they can be interpolated into SeaQuery `Alias`es without an
/// injection surface.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct RecordTypeDecl {
    /// Record-type machine name (unique across all loaded plugins). This is the
    /// type-name string the FR-8 field-access seam and gather key on, in the same
    /// slot an Item content type occupies — so it must not collide with a content
    /// type or another record type. Validated as a machine name.
    pub name: String,

    /// The plugin-owned base table this record type is backed by. Must fall
    /// inside the plugin's effective DB allowlist (migration-owned ∪ `db_tables`)
    /// — enforced at registry build, not here (the allowlist is derived at load).
    /// Validated as a safe SQL identifier here.
    pub table: String,

    /// Primary-key column, of any scalar type — the kernel's read surfaces
    /// compare it as text rather than assuming a uuid. Defaults to `"id"`.
    #[serde(default = "default_id_column")]
    pub id_column: String,

    /// Title/label column surfaced by gather and admin listing. Required.
    pub title_column: String,

    /// Creation-timestamp column. Defaults to `"created"`.
    #[serde(default = "default_created_column")]
    pub created_column: String,

    /// Last-changed-timestamp column. Defaults to `"changed"`.
    #[serde(default = "default_changed_column")]
    pub changed_column: String,

    /// Optional author/owner column (UUID). `None` ⇒ the record type has no
    /// author dimension.
    #[serde(default)]
    pub author_column: Option<String>,

    /// Optional published-flag column (boolean or `status`-style smallint).
    /// `None` ⇒ the record type is **always published** (every row visible to
    /// the record-level filter; field visibility is still governed by the FR-8
    /// seam).
    #[serde(default)]
    pub published_column: Option<String>,

    /// Logical-field-name → column-or-JSONB-path mapping consumed by gather. A
    /// value is either a plain column name (`"venue"`) or a dotted JSONB path
    /// rooted at a JSONB column (`"data.capacity"`). Keys are the logical names a
    /// gather definition references; values are validated as safe field
    /// references so gather can resolve them without an injection surface.
    #[serde(default)]
    pub fields: HashMap<String, String>,
}

/// Declared plugin capabilities — the plugin-boundary contract surface.
///
/// `[capabilities]` keys that were renamed, with their new names. An unknown
/// key is otherwise ignored, so a manifest still naming an old key would load
/// without the capability it meant to declare (for the per-site table key,
/// with its tables shared across every site); it is refused instead.
const RENAMED_CAPABILITIES: &[(&str, &str)] = &[("blog_tables", "site_tables")];

/// Refuses a manifest whose `[capabilities]` table names a key in
/// [`RENAMED_CAPABILITIES`], saying the key's new name.
fn refuse_renamed_capabilities(content: &str, path: &Path) -> Result<()> {
    let table: toml::Table = toml::from_str(content)
        .with_context(|| format!("failed to parse plugin info TOML at {}", path.display()))?;
    let Some(capabilities) = table.get("capabilities").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    for (old, new) in RENAMED_CAPABILITIES {
        if capabilities.contains_key(*old) {
            anyhow::bail!(
                "plugin info at {} declares `[capabilities] {old}`, which is now `{new}`",
                path.display()
            );
        }
    }
    Ok(())
}

/// **Enforced contract surface (PF-2 / D-2 / D-19).** The kernel builds a
/// per-plugin linker from `host_interfaces` (WASM-1 / D-18), confines structured
/// `db` calls to the effective allowlist derived from `db_tables` + migration-owned
/// tables (WASM-2 / D-19), and gates the raw-SQL host functions on `raw_sql`
/// (WASM-2 / D-19).
///
/// # Deny-unless-declared
///
/// When the `[capabilities]` table is absent ([`PluginInfo::capabilities`] is
/// `None`), the plugin receives **no** host interface, an **empty** DB allowlist,
/// and `raw_sql` off — deny-by-default. A plugin that declares `[capabilities]`
/// gets exactly the subset it names.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PluginCapabilities {
    /// Host interfaces this plugin may import (WASM-1 / FR-2-F3), named by their
    /// WIT interface identifier (e.g. `"item-api"`, `"db"`, `"logging"`,
    /// `"crypto-api"`). See [`KNOWN_HOST_INTERFACES`]. An empty list declares that
    /// the plugin imports no host interface.
    ///
    /// Enforced (WASM-1 / D-18): the per-plugin linker exposes only this subset.
    #[serde(default)]
    pub host_interfaces: Vec<String>,

    /// Explicit database-table allowlist (WASM-2 / FR-2-F4 / D-19). **Enforced**:
    /// structured `db` calls (select/insert/update/delete) to a table outside the
    /// effective allowlist are rejected (`table-not-declared`) before any query.
    ///
    /// The kernel's *default* allowlist is **derived from the plugin's
    /// migration-owned tables** — the `CREATE TABLE`s declared in
    /// [`MigrationConfig::files`]. This field is an optional explicit extension for
    /// tables a plugin must touch but does not own through its own migrations.
    ///
    /// Mechanism-agnostic by design (the **Option-B seam**, D-19): the declaration
    /// states *which tables the plugin touches*, not *how the limit is enforced*.
    /// The same list can drive kernel-side allowlist checks in `host/db.rs`
    /// (Option A, the 1.0 plane) or a per-plugin Postgres role `GRANT`ed on exactly
    /// these tables (Option B, post-1.0, opt-in, out-of-band) with no contract change.
    #[serde(default)]
    pub db_tables: Vec<String>,

    /// Whether this plugin may call the raw-SQL host functions `query-raw` /
    /// `execute-raw` (D-19 `execute-raw` disposition). Defaults to `false`: raw SQL
    /// is gated behind this separately-declared capability rather than dropped,
    /// because `ritrovo_importer` (the reference importer) legitimately needs it.
    ///
    /// **Declaring `raw_sql = true` weakens the table-allowlist guarantee for
    /// this plugin**, and it still does. Raw statements are not confined to
    /// [`Self::db_tables`]: the kernel's tables are closed to them, but a
    /// raw-SQL plugin can read and write any other plugin's table the protected
    /// floor does not cover. That remains an accepted,
    /// **declared, auditable** risk, visible in the manifest and reviewable at
    /// install time.
    ///
    /// What the kernel does check, since the raw guard
    /// ([`crate::host::sql_guard`]), is the shape of the statement and the
    /// names in it. Each one is parsed with the PostgreSQL dialect and judged
    /// as a tree rather than by its first keyword: `query-raw` takes a read and
    /// nothing else and runs in a transaction the server opens `READ ONLY`,
    /// `execute-raw` takes one INSERT, UPDATE or DELETE and nothing else,
    /// neither may name a table closed to the plugin
    /// ([`crate::plugin::DbPolicy::is_closed`]) or call a function
    /// that changes session state, reads the server's files or takes a table by
    /// name, and a statement that does not parse is refused.
    ///
    /// So the grant is narrower than it was rather than closed. A per-plugin
    /// database role, with its own `GRANT`s, remains the stronger answer and
    /// stays a post-1.0 option.
    #[serde(default)]
    pub raw_sql: bool,

    /// Whether this plugin may call the AI host function `ai-request` from a
    /// **background** dispatch context — cron (`tap_cron`) or the queue worker
    /// (`tap_queue_worker`) — under the kernel-internal background principal
    /// (P11c / D-40, D-41). Defaults to `false`.
    ///
    /// Gated on the **existing manifest-capability plane** (the same plane as
    /// [`Self::raw_sql`]), *not* a second permission plane: the human `use ai`
    /// permission still governs every web/user AI call unchanged. A background
    /// context has no human identity to carry `use ai`, so the kernel authorizes
    /// its AI call by this declared, auditable capability instead. Without it, a
    /// plugin's `ai-request` from a background context is denied
    /// (`ERR_AI_BACKGROUND_DENIED`); with it, the call proceeds and is attributed
    /// to this plugin in `ai_usage_log` (`user_id = NULL`, `plugin_name = <this>`)
    /// and enforced against this plugin's per-plugin token budget (D-42).
    #[serde(default)]
    pub ai_background: bool,

    /// Whether this plugin may call the `item-api` host functions — `get-item`,
    /// `save-item`, `delete-item`, `query-items` — from a **background**
    /// dispatch context: cron (`tap_cron`) or the queue worker
    /// (`tap_queue_worker`). Defaults to `false`.
    ///
    /// `item-api` decides every call as the user the plugin is acting for. A
    /// background context carries the kernel-internal background principal,
    /// which has no identity and holds no permissions, so there is no user
    /// whose authority the call could act with. Rather than quietly fall back
    /// to kernel authority — which is what these functions used to do for
    /// every caller — the kernel asks the plugin to declare that it needs it,
    /// on the same manifest plane as [`Self::ai_background`] and for the same
    /// reason: a background grant should be visible in the manifest and
    /// reviewable at install time.
    ///
    /// Without it, an `item-api` call from a background context is denied
    /// ([`trovato_sdk::host_errors::ERR_ITEM_BACKGROUND_DENIED`]). With it, the
    /// call proceeds with kernel authority, which is how these functions
    /// behaved everywhere before.
    #[serde(default)]
    pub item_background: bool,

    /// Whether this plugin may call `user-api.load-users`: public facts
    /// (name, status, timezone, language, created) about users it is not
    /// serving, by id. Defaults to `false`.
    ///
    /// A separate grant from declaring `user-api`, on the same manifest plane as
    /// [`Self::ai_background`]: `user-api` answers about the request's own user,
    /// and a plugin that wants to read about other people should say so where
    /// the person installing it can see. Never grants an address; no capability
    /// does. Without it the call is refused
    /// ([`trovato_sdk::host_errors::ERR_USER_DIRECTORY_DENIED`]).
    #[serde(default)]
    pub user_directory: bool,

    /// Whether this plugin may call `mail.send-to-user`: mail one of the
    /// site's own members, by user id, with the kernel resolving the address.
    /// Defaults to `false`.
    ///
    /// Declaring the `mail` interface keeps meaning the site contact address
    /// only, so no installed plugin gains reach to members by upgrading; a
    /// plugin that mails members says so here. Without it the call is refused
    /// ([`trovato_sdk::host_errors::ERR_MAIL_USERS_DENIED`]).
    #[serde(default)]
    pub mail_users: bool,

    /// Whether this plugin may call `mail.send-to-address`: mail one address
    /// the plugin supplies, such as a booking guest's. Defaults to `false`.
    ///
    /// Half of a double opt in: the operator must also name the plugin in
    /// `PLUGIN_MAIL_ADDRESS_ALLOW`. Without both the call is refused
    /// ([`trovato_sdk::host_errors::ERR_MAIL_ADDRESS_DENIED`]).
    #[serde(default)]
    pub mail_addresses: bool,

    /// Maximum total bytes a single streaming HTTP fetch (`http-open` /
    /// `http-read`, P11e / D-50) may transfer over the wire, in bytes.
    ///
    /// **Manifest-declared, kernel-capped (D-50).** The kernel clamps the declared
    /// value to `[1, 16 MB]`; when the field is absent the ceiling is the 1 MB
    /// default (matching the `request` one-shot cap, so a plugin that never
    /// streams sees today's behavior). The clamp lives in
    /// [`CompiledPlugin::http_max_transfer`](crate::plugin::CompiledPlugin::http_max_transfer),
    /// not here, so a manifest can never grant more than the kernel maximum.
    ///
    /// This bounds only the additive streaming path. `request` is unchanged: it
    /// keeps its own fixed 1 MB response-body cap regardless of this field.
    #[serde(default)]
    pub http_max_transfer: Option<u64>,

    /// Functions this plugin exposes for invocation by other plugins (FR-4a).
    ///
    /// Names match the plugin's WASM exports. Deny-by-default: absent or empty
    /// means the plugin exposes no invocable surface. This is the plugin's
    /// public API for `plugin-api::invoke` (Story 2.2 / D-14).
    ///
    /// This is the **callee consent gate** of the FR-4a invocation model
    /// ([pure Model C], approved by Jeremy 2026-06-04): a plugin's internal
    /// functions stay private; only the functions listed here are reachable via
    /// `invoke`. Like [`Self::host_interfaces`] (where `capabilities: None` denies
    /// every host import — the WASM-1 flip, no longer grant-all), invocation has
    /// **no pre-existing consumers to preserve**, so `capabilities: None` and an
    /// absent/empty list are treated identically as *no public functions* —
    /// deny-by-default from day one. The enforcing check lives in
    /// `host/plugin_api.rs::invoke`.
    ///
    /// [pure Model C]: the per-caller restriction (a caller-side `invokes`
    /// allowlist) is deferred post-1.0 as an additive tightening; any plugin
    /// holding the `plugin-api` host capability may call any published function.
    #[serde(default)]
    pub public_functions: Vec<String>,

    /// The plugin's own tables whose rows each belong to one site (BG54a,
    /// `docs/design/hosted-tenancy.md`, "Plugin storage per site"). Optional;
    /// absent or empty declares none.
    ///
    /// Each must also be in [`Self::db_tables`], be a valid SQL identifier and
    /// not be a kernel table, checked when the manifest loads, and must be
    /// created by the plugin's own migrations, checked when they run. After
    /// the plugin's migrations the kernel gives each one a `tenant_id` (the
    /// network tenant by default, so a single site is unchanged), an index on
    /// it and every unique key led by it
    /// ([`crate::plugin::site_tables::make_per_site`]). On a site's own host
    /// the structured `db` calls then read only that site's rows of it and
    /// store that site, and raw SQL naming it is refused there until raw SQL
    /// is scoped too (BG54b).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub site_tables: Vec<String>,
}

/// Configuration for plugin-declared SQL migrations.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MigrationConfig {
    /// Ordered list of SQL migration files relative to the plugin directory.
    #[serde(default)]
    pub files: Vec<String>,

    /// Plugins whose migrations must run before this plugin's migrations.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// Configuration for which taps a plugin implements.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TapConfig {
    /// List of tap function names this plugin exports.
    /// E.g., ["tap_item_info", "tap_item_view", "tap_menu"]
    #[serde(default)]
    pub implements: Vec<String>,

    /// Weight for ordering (lower = higher priority, default 0).
    #[serde(default)]
    pub weight: i32,

    /// Per-tap options (reserved for future use).
    #[serde(default)]
    pub options: HashMap<String, TapOptions>,
}

/// Per-tap configuration options.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TapOptions {
    // Reserved for future use (e.g., field filtering for filtered serialization)
}

/// Known tap names for validation.
pub const KNOWN_TAPS: &[&str] = &[
    // Lifecycle
    "tap_install",
    "tap_enable",
    "tap_disable",
    "tap_uninstall",
    // Content types
    "tap_item_info",
    // Item CRUD
    "tap_item_view",
    "tap_item_view_alter",
    "tap_item_insert",
    "tap_item_update",
    "tap_item_delete",
    "tap_item_presave",
    "tap_item_access",
    "tap_field_access",
    // Categories
    "tap_categories_term_insert",
    "tap_categories_term_update",
    "tap_categories_term_delete",
    // Forms
    "tap_form_alter",
    "tap_form_validate",
    "tap_form_submit",
    "tap_form_ajax",
    // Routing & permissions
    "tap_menu",
    // Serves one HTTP request for a `handler_type = "route"` menu entry: a page
    // for a browser (G-NO-PLUGIN-HTTP; added in KERNEL_API_VERSION (0,99) as
    // `tap_page`; B419e removed its JSON twin: a JSON operation is a tool).
    "tap_page",
    // Page builder: draws the plugin's live components on a page (B651).
    "tap_component",
    "tap_perm",
    // Admin sidebar links and dashboard cards (BL-162).
    "tap_admin_nav",
    // Theme
    "tap_theme",
    "tap_preprocess_item",
    // Search
    "tap_item_update_index",
    // Field kinds a plugin declares (B314), and the two optional taps that
    // validate and render their values.
    "tap_field_kinds",
    "tap_field_validate",
    "tap_field_render",
    // Cron & queues
    "tap_cron",
    "tap_queue_info",
    "tap_queue_worker",
    // Edge cache purge (B303): the kernel dispatches this to whichever
    // enabled plugin implements it when its pending purge set drains.
    "tap_cache_purge",
    // A precise timer the plugin registered is due (added by B278).
    "tap_timer",
    // User
    "tap_user_login",
    "tap_user_logout",
    "tap_user_register",
    "tap_user_update",
    "tap_user_delete",
    "tap_user_export",
    // Account recovery (FR-7c freeze gate — Story 4.5)
    "tap_account_recovery",
    // Provider slot taps (B315): `tap_slot_` plus the slot id with dots as
    // underscores. Called only on a plugin the operator chose for the slot.
    "tap_slot_mail_transport",
    "tap_slot_text_translate",
    "tap_slot_message_send",
    "tap_slot_geo_geocode",
    "tap_slot_file_scan",
    "tap_slot_form_human_check",
    // AI governance
    "tap_ai_request",
    // Superseded by the three assistant taps below, which are dispatched.
    // `tap_chat_actions` never was; it stays declared so no manifest that names
    // it stops loading.
    "tap_chat_actions",
    // AI Assistant (added in KERNEL_API_VERSION (0,102)): a plugin declares what
    // can be configured by conversation, describes the thing being configured,
    // and answers the model's tool calls.
    "tap_assistant_scopes",
    "tap_assistant_context",
    // Tools (B419e): a plugin declares the operations it exposes to machines
    // from `tap_tools` and answers them in `tap_tool`, called only by the
    // kernel's invoker.
    "tap_tools",
    "tap_tool",
    // NOTE: tap_csp_alter removed pre-1.0 (PF-4.1) — zero dispatch + an
    // inferred signature; re-add post-1.0 from a real CSP call site.
    // Comments
    "tap_comment_insert",
    "tap_comment_update",
    "tap_comment_delete",
    "tap_comment_access",
    // Gather extensions
    "tap_gather_extend",
    "tap_ranked_candidates",
    // Owned vocabularies (added by B108 in 0.105.0): resolve an owner
    // route's `{owner}` and decide who administers its terms.
    "tap_vocabulary_owner_access",
    // Groups (B298a): an item or a user joined, left, or changed state or
    // individual roles in a group. A notification.
    "tap_group_relationship",
    // A vote was cast, changed or retracted (B294a). A notification.
    "tap_vote",
];

/// Host interface names a plugin may declare under `[capabilities].host_interfaces`.
///
/// These mirror the `import`ed interfaces in the plugin `world` of
/// `crates/wit/kernel.wit` (the documentation contract). Used only to reject typo'd
/// interface names at manifest-parse time — this is manifest validation, **not**
/// capability enforcement (the per-plugin linker that actually exposes a subset is
/// Epic 2). Keep in sync with the WIT `world plugin` imports.
pub const KNOWN_HOST_INTERFACES: &[&str] = &[
    "item-api",
    "db",
    "variables",
    "request-context",
    "user-api",
    "cache-api",
    "plugin-api",
    "logging",
    "ai-api",
    "crypto-api",
    "http",
    "queue",
    "mail",
    // Filter user text through a text format (added by B71 in 0.105.0).
    "text-format",
    // Run a Gather definition for the request's viewer (added by B80 in 0.105.0;
    // docs/design/plugin-query-surface.md).
    "query",
    // Create and list owned vocabularies (added by B108 in 0.105.0).
    "vocabulary",
    // Set, cancel and read the plugin's own precise timers (added by B278).
    "timer",
    // Turn an address into coordinates through the geo.geocode slot (B320).
    "geo",
    // Membership as the acting user (added by B298c).
    "group-api",
    // Queue a text message (added by B318, after 0.106.0).
    "message",
    // Convert a stored document to Markdown (added by B297c).
    "doc-convert",
    // Cast and retract the acting user's vote (added by BG172 in 0.108.0).
    "vote",
];

fn default_true() -> bool {
    true
}

fn default_api_version() -> String {
    // A manifest that omits `api_version` targets the current kernel API, so this
    // is formatted from KERNEL_API_VERSION rather than written out: there is no
    // literal here to leave behind at a bump.
    let (major, minor) = crate::plugin::KERNEL_API_VERSION;
    format!("{major}.{minor}")
}

fn default_id_column() -> String {
    "id".to_string()
}

fn default_created_column() -> String {
    "created".to_string()
}

fn default_changed_column() -> String {
    "changed".to_string()
}

/// Validate a plain SQL identifier used as a table or column name in a
/// lightweight-record declaration (P11g / D-53).
///
/// Accepts non-empty ASCII identifiers up to Postgres's 63-byte limit that start
/// with a letter or underscore and contain only letters, digits, and
/// underscores. This is the manifest-parse guard that lets the kernel interpolate
/// the name into a SeaQuery `Alias` without an injection surface — the same shape
/// as `is_safe_table_name` in the gather layer.
fn is_valid_sql_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Validate a field-map *value* in a lightweight-record declaration (P11g /
/// D-53). Two forms are accepted, matching exactly what the gather query builder
/// can resolve (`GatherQueryBuilder::field_expr`):
///
/// - a **plain column** — a single safe SQL identifier (`"venue"`), resolved to
///   `table.venue`;
/// - a **JSONB path rooted at the `fields` column** — `"fields.<key>"` or a
///   nested `"fields.<a>.<b>"`, resolved to `table.fields->>'<key>'`. The root is
///   fixed to a `fields jsonb` column, the same convention Items use, so no query
///   builder change is needed and there is no injection surface.
///
/// Any other dotted form (e.g. `"data.capacity"`) is rejected: the builder would
/// silently root it at `fields`, so accepting it into the frozen surface would
/// mean a mapping that does not do what it says. A record type that wants JSONB
/// fields declares a `fields` column, exactly like an Item.
fn is_valid_field_ref(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    match value.split_once('.') {
        None => is_valid_sql_identifier(value),
        Some((root, rest)) => {
            root == "fields" && !rest.is_empty() && rest.split('.').all(is_valid_sql_identifier)
        }
    }
}

impl PluginInfo {
    /// Refuse a kind in `item_tap_kinds` that is not one of `registered`
    /// (the names of the `item_kind` registry), naming the plugin and the kind.
    ///
    /// # Errors
    ///
    /// When a named kind is not registered.
    pub fn check_item_tap_kinds(
        &self,
        registered: &std::collections::HashSet<String>,
    ) -> Result<()> {
        if let Some(kind) = self
            .item_tap_kinds
            .iter()
            .find(|k| !registered.contains(*k))
        {
            let mut known: Vec<&str> = registered.iter().map(String::as_str).collect();
            known.sort_unstable();
            anyhow::bail!(
                "plugin '{}' names \"{kind}\" in item_tap_kinds, which is not a registered item \
                 kind. Registered: {}",
                self.name,
                known.join(", ")
            );
        }
        Ok(())
    }

    /// Whether the manifest grants `raw_sql`: SQL the kernel does not compile,
    /// past the table allowlist, with no viewer, stage or language applied. The
    /// admin plugin listing marks every holder and boot names them
    /// (`docs/plugin-capabilities.md`).
    pub fn holds_raw_sql(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.raw_sql)
    }

    /// Parse a plugin info file from the given path.
    pub fn parse(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read plugin info file: {}", path.display()))?;

        Self::parse_str(&content, path)
    }

    /// [`Self::parse`] for an uninstall, which accepts a manifest refused only
    /// for naming a table closed to plugins: such a plugin does not load, but
    /// an administrator can still remove it and the tables it made.
    pub(crate) fn parse_to_uninstall(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read plugin info file: {}", path.display()))?;
        Self::parse_any_tables(&content, path)
    }

    /// Parse plugin info from a TOML string.
    pub fn parse_str(content: &str, path: &Path) -> Result<Self> {
        let info = Self::parse_any_tables(content, path)?;
        // The kernel's tables are closed to plugins (B365).
        crate::plugin::db_policy::refuse_closed_declarations(&info)?;
        Ok(info)
    }

    /// [`Self::parse_str`] without the check of the tables it declares.
    fn parse_any_tables(content: &str, path: &Path) -> Result<Self> {
        let mut info: PluginInfo = toml::from_str(content).with_context(|| {
            // The name the file declares, so a refused setting says whose it is.
            let plugin = content
                .parse::<toml::Table>()
                .ok()
                .and_then(|t| t.get("name").and_then(|n| n.as_str()).map(str::to_owned));
            match plugin {
                Some(plugin) => format!(
                    "plugin '{plugin}': failed to parse plugin info TOML at {}",
                    path.display()
                ),
                None => format!("failed to parse plugin info TOML at {}", path.display()),
            }
        })?;
        refuse_renamed_capabilities(content, path)?;

        info.config.build_settings(&info.name)?;
        info.validate(path)?;
        Ok(info)
    }

    /// Validate the parsed plugin info.
    fn validate(&self, path: &Path) -> Result<()> {
        // Validate name is not empty
        if self.name.is_empty() {
            anyhow::bail!("plugin info at {} has empty 'name' field", path.display());
        }

        // Validate version is not empty
        if self.version.is_empty() {
            anyhow::bail!(
                "plugin '{}' at {} has empty 'version' field",
                self.name,
                path.display()
            );
        }

        // Validate api_version format (MAJOR.MINOR, both numeric)
        let api_parts: Vec<&str> = self.api_version.split('.').collect();
        if api_parts.len() != 2 || api_parts.iter().any(|p| p.parse::<u32>().is_err()) {
            anyhow::bail!(
                "plugin '{}' at {} has invalid 'api_version' field '{}' (expected MAJOR.MINOR, e.g., '0.2')",
                self.name,
                path.display(),
                self.api_version
            );
        }

        // Validate tap names are known
        for tap in &self.taps.implements {
            if !KNOWN_TAPS.contains(&tap.as_str()) {
                anyhow::bail!(
                    "plugin '{}' declares unknown tap '{}'. Known taps: {}",
                    self.name,
                    tap,
                    KNOWN_TAPS.join(", ")
                );
            }
        }

        // The shape of a kind's name; whether it is registered is checked
        // where the plugin loads, which can read the registry.
        for kind in &self.item_tap_kinds {
            if !crate::content::kind::is_kind_name(kind) {
                anyhow::bail!(
                    "plugin '{}' names \"{kind}\" in item_tap_kinds, which is not a kind's name \
                     (lowercase letters, digits and underscores)",
                    self.name
                );
            }
        }

        // Validate declared host-interface names are known (manifest hygiene only —
        // not capability enforcement, which is Epic 2). Mirrors the KNOWN_TAPS check.
        if let Some(caps) = &self.capabilities {
            for iface in &caps.host_interfaces {
                if !KNOWN_HOST_INTERFACES.contains(&iface.as_str()) {
                    anyhow::bail!(
                        "plugin '{}' declares unknown host interface '{}'. Known interfaces: {}",
                        self.name,
                        iface,
                        KNOWN_HOST_INTERFACES.join(", ")
                    );
                }
            }
        }

        // Tables declared per site (BG54a): the plugin's own, declared, and
        // named so the kernel's DDL on them can name them.
        if let Some(caps) = &self.capabilities {
            for table in &caps.site_tables {
                if !is_valid_sql_identifier(table) {
                    anyhow::bail!(
                        "plugin '{}' declares '{table}' in site_tables, which is not a valid \
                         table name",
                        self.name
                    );
                }
                // The kernel names the table unquoted in its DDL and the
                // backfill, where PostgreSQL folds it to lowercase: `Item`
                // would be the kernel's `item`. A lowercase name is checked
                // against the kernel's tables as PostgreSQL will read it.
                if table.as_str() != table.to_ascii_lowercase() {
                    anyhow::bail!(
                        "plugin '{}' declares '{table}' in site_tables: a table declared per \
                         site is named in lowercase",
                        self.name
                    );
                }
                if !caps.db_tables.contains(table) {
                    anyhow::bail!(
                        "plugin '{}' declares '{table}' in site_tables but not in db_tables",
                        self.name
                    );
                }
                if crate::tenant_scope::is_kernel_scoped_table(table)
                    || crate::plugin::db_policy::is_protected_table(table)
                {
                    anyhow::bail!(
                        "plugin '{}' declares '{table}' in site_tables, which is a kernel \
                         table: only a plugin's own tables are declared per site",
                        self.name
                    );
                }
            }
        }

        // Provider slots (B315): an offered slot must exist, the plugin must
        // implement the slot's tap, and must not declare a host interface the
        // slot forbids (a mail transport that also held `mail` could send
        // through itself).
        for id in &self.slots.provides {
            let Some(def) = crate::slots::slot(id) else {
                anyhow::bail!(
                    "plugin '{}' offers unknown slot '{}'. Known slots: {}",
                    self.name,
                    id,
                    crate::slots::SLOTS
                        .iter()
                        .map(|s| s.id)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            };
            if !self.taps.implements.iter().any(|t| t == def.tap) {
                anyhow::bail!(
                    "plugin '{}' offers slot '{}' but does not implement {}",
                    self.name,
                    id,
                    def.tap
                );
            }
            if let Some(caps) = &self.capabilities
                && let Some(bad) = caps
                    .host_interfaces
                    .iter()
                    .find(|i| def.forbidden_interfaces.contains(&i.as_str()))
            {
                anyhow::bail!(
                    "plugin '{}' offers slot '{}' and also declares the '{}' host interface, which a provider of that slot must not",
                    self.name,
                    id,
                    bad
                );
            }
        }

        // A declared call interval must belong to a slot the plugin offers and
        // stay within an hour: it is a pause the kernel enforces per call.
        for (id, ms) in &self.slots.min_interval_ms {
            if !self.slots.provides.contains(id) {
                anyhow::bail!(
                    "plugin '{}' declares a minimum interval for slot '{}' but does not offer it",
                    self.name,
                    id
                );
            }
            if *ms > MAX_SLOT_MIN_INTERVAL_MS {
                anyhow::bail!(
                    "plugin '{}' declares a {} ms minimum interval for slot '{}'; the most is {} ms",
                    self.name,
                    ms,
                    id,
                    MAX_SLOT_MIN_INTERVAL_MS
                );
            }
        }

        // A declared input must belong to a slot the plugin offers, and be one
        // of the two things a scanner can be handed.
        for (id, what) in &self.slots.input {
            if !self.slots.provides.contains(id) {
                anyhow::bail!(
                    "plugin '{}' declares an input for slot '{}' but does not offer it",
                    self.name,
                    id
                );
            }
            if id == crate::slots::FILE_SCAN && what != "bytes" && what != "hash" {
                anyhow::bail!(
                    "plugin '{}' declares input '{}' for slot '{}'; it must be \"bytes\" or \"hash\"",
                    self.name,
                    what,
                    id
                );
            }
        }

        // Validate migration file paths: must be relative, no traversal, .sql only
        for file in &self.migrations.files {
            let p = Path::new(file);
            if p.is_absolute() {
                anyhow::bail!(
                    "plugin '{}': migration file '{}' must be a relative path",
                    self.name,
                    file
                );
            }
            if p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                anyhow::bail!(
                    "plugin '{}': migration file '{}' contains '..' path segment",
                    self.name,
                    file
                );
            }
            if !file.ends_with(".sql") {
                anyhow::bail!(
                    "plugin '{}': migration file '{}' must have .sql extension",
                    self.name,
                    file
                );
            }
        }

        // Access fields (B411): machine names, each once per type.
        for (item_type, fields) in &self.access.fields {
            if !crate::routes::helpers::is_valid_machine_name(item_type) {
                anyhow::bail!(
                    "plugin info at {} declares access fields for '{item_type}', \
                     which is not a valid item type machine name",
                    path.display()
                );
            }
            let mut seen = std::collections::HashSet::new();
            for field in fields {
                if !crate::routes::helpers::is_valid_machine_name(field) {
                    anyhow::bail!(
                        "plugin info at {} declares access field '{field}' for \
                         '{item_type}', which is not a valid field machine name",
                        path.display()
                    );
                }
                if !seen.insert(field.as_str()) {
                    anyhow::bail!(
                        "plugin info at {} declares access field '{field}' for \
                         '{item_type}' twice",
                        path.display()
                    );
                }
            }
        }

        // Vocabulary owners (B108): the owner type and the route shape.
        let mut seen_owner_types: std::collections::HashSet<&str> =
            std::collections::HashSet::new();
        for owner in &self.vocabulary_owners {
            if let Err(problem) = crate::content::owned_vocabulary::check_declaration(owner) {
                anyhow::bail!(
                    "plugin info at {} declares vocabulary owner '{}': {problem}",
                    path.display(),
                    owner.owner_type
                );
            }
            if !seen_owner_types.insert(owner.owner_type.as_str()) {
                anyhow::bail!(
                    "plugin info at {} declares vocabulary owner '{}' twice",
                    path.display(),
                    owner.owner_type
                );
            }
        }

        // Validate lightweight-record declarations (P11g / D-53). Structural only:
        // machine-name for the type, safe SQL identifiers for the table and every
        // column, safe field references for the map values. The allowlist
        // cross-check (table ∈ effective DB allowlist) and cross-plugin name
        // uniqueness are enforced at registry build, where the derived allowlist
        // and the full set of loaded plugins are known.
        let mut seen_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for rt in &self.record_types {
            if !crate::routes::helpers::is_valid_machine_name(&rt.name) {
                anyhow::bail!(
                    "plugin '{}': record type name '{}' is not a valid machine name \
                     (lowercase letter first, then lowercase letters, digits, underscores)",
                    self.name,
                    rt.name
                );
            }
            if !seen_names.insert(rt.name.as_str()) {
                anyhow::bail!(
                    "plugin '{}': record type '{}' is declared more than once",
                    self.name,
                    rt.name
                );
            }
            // Every structural column (table, id, title, timestamps, and the
            // optional author/published) must be a safe SQL identifier.
            let mut columns: Vec<(&str, &str)> = vec![
                ("table", rt.table.as_str()),
                ("id_column", rt.id_column.as_str()),
                ("title_column", rt.title_column.as_str()),
                ("created_column", rt.created_column.as_str()),
                ("changed_column", rt.changed_column.as_str()),
            ];
            if let Some(author) = &rt.author_column {
                columns.push(("author_column", author.as_str()));
            }
            if let Some(published) = &rt.published_column {
                columns.push(("published_column", published.as_str()));
            }
            for (field, value) in columns {
                if !is_valid_sql_identifier(value) {
                    anyhow::bail!(
                        "plugin '{}': record type '{}' has an invalid {} '{}' \
                         (must be a safe SQL identifier: letter/underscore first, \
                         then letters, digits, underscores; ≤63 bytes)",
                        self.name,
                        rt.name,
                        field,
                        value
                    );
                }
            }
            // Field-map keys are logical names (machine names); values are safe
            // column-or-JSONB-path references.
            for (logical, target) in &rt.fields {
                if !crate::routes::helpers::is_valid_machine_name(logical) {
                    anyhow::bail!(
                        "plugin '{}': record type '{}' maps invalid logical field name '{}' \
                         (must be a valid machine name)",
                        self.name,
                        rt.name,
                        logical
                    );
                }
                if !is_valid_field_ref(target) {
                    anyhow::bail!(
                        "plugin '{}': record type '{}' maps field '{}' to invalid target '{}' \
                         (must be a column name or dotted JSONB path of safe identifiers)",
                        self.name,
                        rt.name,
                        logical,
                        target
                    );
                }
            }
        }

        // Config tables (B92). Structural only, like record types: the check
        // that each one is a table this plugin's migrations create, and that no
        // two plugins name the same one, happens where every manifest and the
        // migrations are at hand (`config_storage::plugin_config`).
        let mut seen_tables: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for table in &self.config.tables {
            if !is_valid_sql_identifier(table) || table.chars().any(|c| c.is_ascii_uppercase()) {
                anyhow::bail!(
                    "plugin '{}': config table '{}' is not a valid table name \
                     (lowercase letter or underscore first, then lowercase letters, digits, \
                     underscores; ≤63 bytes)",
                    self.name,
                    table
                );
            }
            if !seen_tables.insert(table.as_str()) {
                anyhow::bail!(
                    "plugin '{}': config table '{}' is declared more than once",
                    self.name,
                    table
                );
            }
        }
        // Secret columns (B130): only of a declared table, each a valid
        // column name, none twice.
        for (table, columns) in &self.config.secret_columns {
            if !seen_tables.contains(table.as_str()) {
                anyhow::bail!(
                    "plugin '{}': secret_columns names table '{}', which is not in \
                     [config] tables",
                    self.name,
                    table
                );
            }
            let mut seen_columns: std::collections::HashSet<&str> =
                std::collections::HashSet::new();
            for column in columns {
                if !is_valid_sql_identifier(column)
                    || column.chars().any(|c| c.is_ascii_uppercase())
                {
                    anyhow::bail!(
                        "plugin '{}': secret column '{}' of table '{}' is not a valid \
                         column name",
                        self.name,
                        column,
                        table
                    );
                }
                if !seen_columns.insert(column.as_str()) {
                    anyhow::bail!(
                        "plugin '{}': secret column '{}' of table '{}' is declared more \
                         than once",
                        self.name,
                        column,
                        table
                    );
                }
            }
        }

        Ok(())
    }

    /// Whether this plugin declares API `(major, minor)` or a later one: it
    /// was built knowing what that API does. An `api_version` that does not
    /// parse declares none.
    pub fn declares_api_at_least(&self, (major, minor): (u32, u32)) -> bool {
        let mut parts = self.api_version.split('.').map(str::parse::<u32>);
        match (parts.next(), parts.next(), parts.next()) {
            (Some(Ok(m)), Some(Ok(n)), None) => (m, n) >= (major, minor),
            _ => false,
        }
    }

    /// Check if this plugin's declared API version is compatible with the kernel.
    ///
    /// Rule: plugin MAJOR == kernel MAJOR AND plugin MINOR <= kernel MINOR.
    /// A plugin built for an API works on a kernel serving that same API. A plugin
    /// built for a future minor does NOT work on an older kernel, because the
    /// host functions it expects may not exist. A plugin built for a different
    /// major does not work at all (see [`super::KERNEL_API_VERSION`]).
    pub fn check_api_compatibility(&self) -> Result<()> {
        use super::KERNEL_API_VERSION;

        let parts: Vec<u32> = self
            .api_version
            .split('.')
            .filter_map(|p| p.parse().ok())
            .collect();

        if parts.len() != 2 {
            anyhow::bail!(
                "plugin '{}' has invalid api_version '{}'",
                self.name,
                self.api_version
            );
        }

        let (plugin_major, plugin_minor) = (parts[0], parts[1]);
        let (kernel_major, kernel_minor) = KERNEL_API_VERSION;

        if plugin_major != kernel_major {
            anyhow::bail!(
                "plugin '{}' requires API {}.{} but kernel provides API {}.{}. \
                 Major version mismatch — plugin is incompatible with this kernel.",
                self.name,
                plugin_major,
                plugin_minor,
                kernel_major,
                kernel_minor
            );
        }

        if plugin_minor > kernel_minor {
            anyhow::bail!(
                "plugin '{}' requires API {}.{} but kernel provides API {}.{}. \
                 Plugin requires a newer kernel (API {}.{}+).",
                self.name,
                plugin_major,
                plugin_minor,
                kernel_major,
                kernel_minor,
                plugin_major,
                plugin_minor
            );
        }

        Ok(())
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_info() {
        let toml = r#"
name = "trovato_blog"
description = "Provides a blog content type"
version = "1.0.0"
dependencies = ["item", "categories"]

[taps]
implements = ["tap_item_info", "tap_item_view", "tap_menu", "tap_perm"]
weight = 0
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert_eq!(info.name, "trovato_blog");
        assert_eq!(info.version, "1.0.0");
        assert_eq!(info.dependencies, vec!["item", "categories"]);
        assert_eq!(info.taps.implements.len(), 4);
        assert_eq!(info.taps.weight, 0);
    }

    #[test]
    fn parse_minimal_info() {
        let toml = r#"
name = "minimal"
description = "A minimal plugin"
version = "0.1.0"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert_eq!(info.name, "minimal");
        assert!(info.dependencies.is_empty());
        assert!(info.taps.implements.is_empty());
        assert_eq!(info.taps.weight, 0);
    }

    #[test]
    fn parse_config_tables() {
        let toml = r#"
name = "shortlinks"
description = "Shortlinks"
version = "1.0.0"

[config]
tables = ["shortlink", "shortlink_group"]
"#;
        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert_eq!(info.config.tables, vec!["shortlink", "shortlink_group"]);

        let minimal = PluginInfo::parse_str(
            "name = \"m\"\ndescription = \"m\"\nversion = \"0.1.0\"\n",
            Path::new("test.toml"),
        )
        .unwrap();
        assert!(
            minimal.config.tables.is_empty(),
            "absent [config] declares nothing"
        );
    }

    #[test]
    fn reject_bad_config_table_names() {
        for bad in ["\"Redirect\"", "\"redirect; drop\"", "\"\"", "\"a\", \"a\""] {
            let toml = format!(
                "name = \"m\"\ndescription = \"m\"\nversion = \"0.1.0\"\n[config]\ntables = [{bad}]\n"
            );
            assert!(
                PluginInfo::parse_str(&toml, Path::new("test.toml")).is_err(),
                "tables = [{bad}] must be refused"
            );
        }
    }

    #[test]
    fn parse_secret_columns() {
        let toml = r#"
name = "hooks"
description = "Hooks"
version = "1.0.0"

[config]
tables = ["webhook"]
secret_columns = { webhook = ["secret"] }
"#;
        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert_eq!(
            info.config.secret_columns.get("webhook"),
            Some(&vec!["secret".to_string()])
        );
        let minimal = PluginInfo::parse_str(
            "name = \"m\"\ndescription = \"m\"\nversion = \"0.1.0\"\n[config]\ntables = [\"t\"]\n",
            Path::new("test.toml"),
        )
        .unwrap();
        assert!(minimal.config.secret_columns.is_empty());
    }

    #[test]
    fn reject_bad_secret_columns() {
        for bad in [
            "{ other = [\"secret\"] }",
            "{ t = [\"Secret\"] }",
            "{ t = [\"a; drop\"] }",
            "{ t = [\"s\", \"s\"] }",
        ] {
            let toml = format!(
                "name = \"m\"\ndescription = \"m\"\nversion = \"0.1.0\"\n[config]\n\
                 tables = [\"t\"]\nsecret_columns = {bad}\n"
            );
            assert!(
                PluginInfo::parse_str(&toml, Path::new("test.toml")).is_err(),
                "secret_columns = {bad} must be refused"
            );
        }
    }

    fn wrap_settings(body: &str) -> String {
        format!("name = \"m\"\ndescription = \"m\"\nversion = \"0.1.0\"\n{body}")
    }

    #[test]
    fn parse_each_allowed_setting_kind_in_manifest_order() {
        use crate::settings_schema::FieldKind;
        let toml = r#"
name = "settings_fixture"
description = "Settings"
version = "1.0.0"

[config]
settings_summary = "What this changes: how the fixture behaves."

[config.settings.zeta]
label = "A text"
type = "text"
max_length = 40
min_length = 2
default = "hello"
section = "Basics"

[config.settings.notes]
label = "Notes"
type = "text"
multiline = true

[config.settings.an_integer]
label = "An integer"
type = "integer"
min = 1
max = 10
default = 5

[config.settings.a_number]
label = "A number"
type = "number"
min = 0.5

[config.settings.a_flag]
label = "A flag"
type = "boolean"
default = true

[config.settings.mode]
label = "Mode"
type = "select"
options = [{ value = "a", label = "A" }, { value = "b" }]
default = "a"

[config.settings.endpoint]
label = "Endpoint"
type = "url"

[config.settings.timeout]
label = "Timeout"
type = "duration"
max = 60000
advanced = true

[config.settings.contact]
label = "Contact"
type = "email"

[config.settings.a_secret]
label = "A secret"
type = "secret"
"#;
        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let schema = &info.config.settings;
        let names: Vec<&str> = schema.settings().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "zeta",
                "notes",
                "an_integer",
                "a_number",
                "a_flag",
                "mode",
                "endpoint",
                "timeout",
                "contact",
                "a_secret"
            ],
            "manifest order, not alphabetical"
        );
        assert!(info.config.declares_settings());
        assert!(info.config.settings_summary.is_some());
        assert_eq!(
            schema.setting("zeta").unwrap().section.as_deref(),
            Some("Basics")
        );
        assert!(schema.setting("timeout").unwrap().advanced);
        assert!(matches!(
            schema.setting("notes").unwrap().kind,
            FieldKind::Text {
                multiline: true,
                ..
            }
        ));
        assert!(matches!(
            schema.setting("a_secret").unwrap().kind,
            FieldKind::Secret { max_length: 512 }
        ));
        assert!(matches!(
            schema.setting("contact").unwrap().kind,
            FieldKind::Email
        ));

        let minimal = PluginInfo::parse_str(
            "name = \"m\"\ndescription = \"m\"\nversion = \"0.1.0\"\n",
            Path::new("test.toml"),
        )
        .unwrap();
        assert!(
            !minimal.config.declares_settings(),
            "absent [config.settings] declares nothing"
        );
    }

    #[test]
    fn reject_bad_settings_naming_plugin_and_setting() {
        let cases = [
            // Kinds a plugin setting cannot use.
            (
                "image",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"image\"\n",
            ),
            (
                "reference",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"reference\"\ntarget = \"item\"\n",
            ),
            (
                "rich_text",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"rich_text\"\n",
            ),
            (
                "json",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"json\"\n",
            ),
            // The old names this schema replaced.
            (
                "string",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"string\"\n",
            ),
            (
                "bool",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"bool\"\n",
            ),
            // Name outside [a-z0-9_].
            (
                "Bad-Name",
                "[config.settings.\"Bad-Name\"]\nlabel = \"X\"\ntype = \"text\"\n",
            ),
            (
                "Upper",
                "[config.settings.Upper]\nlabel = \"X\"\ntype = \"text\"\n",
            ),
            // The settings form's own submit button.
            (
                "op",
                "[config.settings.op]\nlabel = \"X\"\ntype = \"text\"\n",
            ),
            // A key that does not apply to the type, and a misspelled one.
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"text\"\nmin = 1\n",
            ),
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"text\"\nmax_lenght = 10\n",
            ),
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"boolean\"\nmax_length = 10\n",
            ),
            // min above max.
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"integer\"\nmin = 10\nmax = 1\n",
            ),
            // A default of the wrong type, or outside its range.
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"integer\"\ndefault = \"nope\"\n",
            ),
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"integer\"\nmin = 1\nmax = 5\ndefault = 9\n",
            ),
            // A default on a secret.
            (
                "x",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"secret\"\ndefault = \"shh\"\n",
            ),
            // A stored key over the 64 byte site_config.key limit.
            (
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "[config.settings.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa]\nlabel = \"X\"\ntype = \"text\"\n",
            ),
            // A constraint naming a setting that is not declared.
            (
                "y",
                "[config.settings.x]\nlabel = \"X\"\ntype = \"boolean\"\n\
                 [[config.settings_constraints]]\nrule = \"requires\"\nwhen = \"x\"\nthen = \"y\"\n",
            ),
            // A summary that does not lead with the fixed words.
            (
                "settings_summary",
                "[config]\nsettings_summary = \"Changes things.\"\n\
                 [config.settings.x]\nlabel = \"X\"\ntype = \"text\"\n",
            ),
        ];
        for (needle, body) in cases {
            let err = PluginInfo::parse_str(&wrap_settings(body), Path::new("test.toml"))
                .expect_err(&format!("must be refused: {body}"));
            let message = format!("{err:#}");
            assert!(
                message.contains("'m'") || message.contains("m:"),
                "names the plugin: {message}"
            );
            assert!(message.contains(needle), "names {needle}: {message}");
        }
    }

    #[test]
    fn more_than_twelve_plain_settings_are_refused_but_advanced_ones_do_not_count() {
        let many = |plain: usize, advanced: usize| {
            let mut body = String::new();
            for i in 0..plain {
                body += &format!("[config.settings.p{i}]\nlabel = \"P\"\ntype = \"text\"\n");
            }
            for i in 0..advanced {
                body += &format!(
                    "[config.settings.a{i}]\nlabel = \"A\"\ntype = \"text\"\nadvanced = true\n"
                );
            }
            wrap_settings(&body)
        };
        assert!(PluginInfo::parse_str(&many(12, 5), Path::new("t.toml")).is_ok());
        let err = PluginInfo::parse_str(&many(13, 0), Path::new("t.toml")).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("'m'") && message.contains("13"),
            "{message}"
        );
    }

    #[test]
    fn settings_constraints_are_read_and_checked() {
        let ok = "[config.settings.low]\nlabel = \"Low\"\ntype = \"integer\"\n\
                  [config.settings.high]\nlabel = \"High\"\ntype = \"integer\"\n\
                  [[config.settings_constraints]]\nrule = \"min_le_max\"\nmin = \"low\"\nmax = \"high\"\n";
        let info = PluginInfo::parse_str(&wrap_settings(ok), Path::new("t.toml")).unwrap();
        assert_eq!(info.config.settings.constraints().len(), 1);
        let bad = ok.replace("max = \"high\"", "max = \"nowhere\"");
        assert!(PluginInfo::parse_str(&wrap_settings(&bad), Path::new("t.toml")).is_err());
    }

    #[test]
    fn parse_record_type_declaration() {
        let toml = r#"
name = "trovato_events"
description = "Lightweight conference records"
version = "1.0.0"

[[record_types]]
name = "conference"
table = "conf_records"
title_column = "name"
author_column = "owner_id"
published_column = "is_public"

[record_types.fields]
venue = "location"
capacity = "fields.capacity"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert_eq!(info.record_types.len(), 1);
        let rt = &info.record_types[0];
        assert_eq!(rt.name, "conference");
        assert_eq!(rt.table, "conf_records");
        // Defaults applied for the columns the manifest omitted.
        assert_eq!(rt.id_column, "id");
        assert_eq!(rt.created_column, "created");
        assert_eq!(rt.changed_column, "changed");
        assert_eq!(rt.title_column, "name");
        assert_eq!(rt.author_column.as_deref(), Some("owner_id"));
        assert_eq!(rt.published_column.as_deref(), Some("is_public"));
        assert_eq!(rt.fields.get("venue").map(String::as_str), Some("location"));
        assert_eq!(
            rt.fields.get("capacity").map(String::as_str),
            Some("fields.capacity")
        );
    }

    #[test]
    fn reject_record_type_nonfields_jsonb_root() {
        // A dotted target whose root is not `fields` is rejected — the builder
        // would silently root it at the `fields` column, so it must not enter the
        // frozen surface.
        let toml = r#"
name = "trovato_events"
description = "Mistaken JSONB root"
version = "1.0.0"

[[record_types]]
name = "conference"
table = "conf_records"
title_column = "name"

[record_types.fields]
capacity = "data.capacity"
"#;

        let err = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap_err();
        assert!(err.to_string().contains("invalid target"));
    }

    #[test]
    fn parse_record_type_minimal_always_published() {
        let toml = r#"
name = "trovato_events"
description = "Minimal record type"
version = "1.0.0"

[[record_types]]
name = "note"
table = "notes"
title_column = "subject"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let rt = &info.record_types[0];
        // No author dimension, always published (field visibility still via FR-8).
        assert!(rt.author_column.is_none());
        assert!(rt.published_column.is_none());
        assert!(rt.fields.is_empty());
    }

    #[test]
    fn reject_record_type_invalid_name() {
        let toml = r#"
name = "trovato_events"
description = "Bad record type name"
version = "1.0.0"

[[record_types]]
name = "Conference"
table = "conf_records"
title_column = "name"
"#;

        let err = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap_err();
        assert!(err.to_string().contains("valid machine name"));
    }

    #[test]
    fn reject_record_type_injection_in_column() {
        let toml = r#"
name = "trovato_events"
description = "Injection attempt in a column name"
version = "1.0.0"

[[record_types]]
name = "conference"
table = "conf_records"
title_column = "name; DROP TABLE item"
"#;

        let err = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap_err();
        assert!(err.to_string().contains("invalid title_column"));
    }

    #[test]
    fn reject_record_type_injection_in_field_target() {
        let toml = r#"
name = "trovato_events"
description = "Injection attempt in a mapped field target"
version = "1.0.0"

[[record_types]]
name = "conference"
table = "conf_records"
title_column = "name"

[record_types.fields]
venue = "location); DROP TABLE item; --"
"#;

        let err = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap_err();
        assert!(err.to_string().contains("invalid target"));
    }

    #[test]
    fn reject_duplicate_record_type_name_in_manifest() {
        let toml = r#"
name = "trovato_events"
description = "Duplicate record type name"
version = "1.0.0"

[[record_types]]
name = "conference"
table = "conf_records"
title_column = "name"

[[record_types]]
name = "conference"
table = "other_records"
title_column = "label"
"#;

        let err = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap_err();
        assert!(err.to_string().contains("declared more than once"));
    }

    #[test]
    fn a_renamed_capability_key_is_refused_with_its_new_name() {
        let toml = r#"
name = "old_key"
description = "Old key"
version = "1.0.0"
api_version = "0.1"

[capabilities]
host_interfaces = ["db"]
db_tables = ["note"]
"#
        .to_string()
            + RENAMED_CAPABILITIES[0].0
            + " = [\"note\"]\n";
        let error = PluginInfo::parse_str(&toml, Path::new("old_key.info.toml"))
            .expect_err("a renamed key is refused");
        assert!(
            error.to_string().contains("which is now `site_tables`"),
            "{error}"
        );

        let renamed = toml.replace(RENAMED_CAPABILITIES[0].0, "site_tables");
        let info = PluginInfo::parse_str(&renamed, Path::new("old_key.info.toml"))
            .expect("the new key parses");
        assert_eq!(
            info.capabilities.expect("capabilities").site_tables,
            vec!["note".to_string()]
        );
    }

    #[test]
    fn reject_unknown_tap() {
        let toml = r#"
name = "bad"
description = "Bad plugin"
version = "1.0.0"

[taps]
implements = ["tap_unknown_function"]
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown tap"));
    }

    #[test]
    fn reject_empty_name() {
        let toml = r#"
name = ""
description = "Empty name"
version = "1.0.0"
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty 'name'"));
    }

    #[test]
    fn reject_empty_version() {
        let toml = r#"
name = "test"
description = "Empty version"
version = ""
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty 'version'"));
    }

    #[test]
    fn parse_migration_config() {
        let toml = r#"
name = "sample_plugin"
description = "A plugin that ships migrations"
version = "1.0.0"

[migrations]
files = ["migrations/001_create_devices.sql", "migrations/002_create_events.sql"]
depends_on = ["trovato_blog"]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert_eq!(info.migrations.files.len(), 2);
        assert_eq!(
            info.migrations.files[0],
            "migrations/001_create_devices.sql"
        );
        assert_eq!(info.migrations.depends_on, vec!["trovato_blog"]);
    }

    #[test]
    fn parse_no_migrations_defaults_empty() {
        let toml = r#"
name = "simple"
description = "No migrations"
version = "1.0.0"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert!(info.migrations.files.is_empty());
        assert!(info.migrations.depends_on.is_empty());
    }

    #[test]
    fn reject_migration_path_traversal() {
        let toml = r#"
name = "evil"
description = "Path traversal"
version = "1.0.0"

[migrations]
files = ["../../../etc/passwd.sql"]
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains(".."));
    }

    #[test]
    fn reject_migration_absolute_path() {
        let toml = r#"
name = "evil"
description = "Absolute path"
version = "1.0.0"

[migrations]
files = ["/tmp/malicious.sql"]
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("relative path"));
    }

    #[test]
    fn reject_migration_non_sql() {
        let toml = r#"
name = "bad"
description = "Non-SQL migration"
version = "1.0.0"

[migrations]
files = ["migrations/001_create.txt"]
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains(".sql"));
    }

    #[test]
    fn parse_default_enabled_false() {
        let toml = r#"
name = "argus"
description = "News intelligence"
version = "1.0.0"
default_enabled = false
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert!(!info.default_enabled);
    }

    #[test]
    fn default_enabled_is_true_when_omitted() {
        let toml = r#"
name = "trovato_blog"
description = "Blog plugin"
version = "1.0.0"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert!(info.default_enabled);
    }

    #[test]
    fn default_api_version_is_the_current_kernel_api() {
        // The fixture names the kernel's own version so that it stays a manifest
        // for the current release without naming a literal that a bump leaves
        // behind.
        let toml = format!(
            r#"
name = "test_plugin"
description = "test"
version = "{}"
"#,
            env!("CARGO_PKG_VERSION")
        );
        let info: PluginInfo = toml::from_str(&toml).unwrap();
        let (major, minor) = super::super::KERNEL_API_VERSION;
        assert_eq!(info.api_version, format!("{major}.{minor}"));
    }

    #[test]
    fn explicit_api_version_parses() {
        // Built from the kernel's own version for the same reason as the fixture
        // above: an explicit api_version is what a current plugin declares, and
        // spelling it out would be one more literal to move.
        let (major, minor) = super::super::KERNEL_API_VERSION;
        let api = format!("{major}.{minor}");
        let toml = format!(
            r#"
name = "test_plugin"
description = "test"
version = "{}"
api_version = "{api}"
"#,
            env!("CARGO_PKG_VERSION")
        );
        let info: PluginInfo = toml::from_str(&toml).unwrap();
        assert_eq!(info.api_version, api);
    }

    #[test]
    fn invalid_api_version_rejected() {
        let toml = r#"
name = "test_plugin"
description = "test"
version = "1.0.0"
api_version = "abc"
"#;
        let info: PluginInfo = toml::from_str(toml).unwrap();
        let result = info.validate(std::path::Path::new("/test"));
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("invalid 'api_version'")
        );
    }

    #[test]
    fn three_part_api_version_rejected() {
        let toml = r#"
name = "test_plugin"
description = "test"
version = "1.0.0"
api_version = "1.2.3"
"#;
        let info: PluginInfo = toml::from_str(toml).unwrap();
        let result = info.validate(std::path::Path::new("/test"));
        assert!(result.is_err());
    }

    #[test]
    fn api_compat_same_version_ok() {
        // The kernel's own API version, built from the constant, so this names no
        // literal and cannot be left behind at a bump.
        let (major, minor) = super::super::KERNEL_API_VERSION;
        let info = make_info(&format!("{major}.{minor}"));
        assert!(info.check_api_compatibility().is_ok());
    }

    #[test]
    fn api_compat_older_minor_accepted() {
        // Same major, lower minor: accepted, because the rule is a compatibility
        // gate (does this kernel provide everything the plugin asks for?) and a
        // current kernel provides everything a 0.2-era manifest declared. It is
        // NOT a provenance check; see the KERNEL_API_VERSION docs. Nothing was
        // ever released against the pre-freeze API, so no such plugin exists.
        let info = make_info("0.2");
        assert!(info.check_api_compatibility().is_ok());
    }

    #[test]
    fn api_compat_newer_minor_rejected() {
        // A future minor requires a newer kernel: it may call host functions
        // this kernel does not export. One minor above the kernel's own, derived
        // rather than written, so the pair moves with the project version.
        let (major, minor) = super::super::KERNEL_API_VERSION;
        let info = make_info(&format!("{major}.{}", minor + 1));
        let err = info.check_api_compatibility().unwrap_err();
        assert!(err.to_string().contains("requires a newer kernel"));
    }

    #[test]
    fn api_compat_major_mismatch_rejected() {
        // A different major is incompatible in either direction. Once the
        // project reaches 1.0 this is the case that keeps a 1.x plugin off a
        // 0.x kernel.
        let info = make_info("1.0");
        let err = info.check_api_compatibility().unwrap_err();
        assert!(err.to_string().contains("Major version mismatch"));

        let info = make_info("2.0");
        let err = info.check_api_compatibility().unwrap_err();
        assert!(err.to_string().contains("Major version mismatch"));
    }

    fn make_info(api_version: &str) -> PluginInfo {
        PluginInfo {
            name: "test_plugin".to_string(),
            description: "test".to_string(),
            version: "1.0.0".to_string(),
            api_version: api_version.to_string(),
            default_enabled: true,
            dependencies: vec![],
            taps: super::TapConfig::default(),
            migrations: super::MigrationConfig::default(),
            capabilities: None,
            record_types: vec![],
            slots: Default::default(),
            config: Default::default(),
            vocabulary_owners: Vec::new(),
            item_tap_kinds: Vec::new(),
            access: Default::default(),
        }
    }

    #[test]
    fn parse_access_fields() {
        let toml = r#"
name = "audience"
description = "test"
version = "1.0.0"

[access]
fields = { trip = ["field_audience"], event = ["field_audience", "field_venue"] }
"#;
        let info = PluginInfo::parse_str(toml, Path::new("audience.info.toml")).unwrap();
        assert_eq!(info.access.fields_for("trip"), ["field_audience"]);
        assert_eq!(
            info.access.fields_for("event"),
            ["field_audience", "field_venue"]
        );
        assert!(info.access.fields_for("page").is_empty());
    }

    #[test]
    fn parse_without_access_declares_nothing() {
        let toml = "name = \"plain\"\ndescription = \"t\"\nversion = \"1.0.0\"\n";
        let info = PluginInfo::parse_str(toml, Path::new("plain.info.toml")).unwrap();
        assert_eq!(info.access, AccessDecl::default());
    }

    #[test]
    fn parse_rejects_bad_access_fields() {
        for table in [
            r#"fields = { "Trip Type" = ["field_audience"] }"#,
            r#"fields = { trip = ["field audience"] }"#,
            r#"fields = { trip = ["field_audience", "field_audience"] }"#,
        ] {
            let toml = format!(
                "name = \"bad\"\ndescription = \"t\"\nversion = \"1.0.0\"\n[access]\n{table}\n"
            );
            assert!(
                PluginInfo::parse_str(&toml, Path::new("bad.info.toml")).is_err(),
                "{table}"
            );
        }
    }

    #[test]
    fn parse_no_capabilities_defaults_none() {
        // A manifest with no [capabilities] table parses with capabilities ==
        // None, which is deny-all under the WASM-1 flip (no host interface
        // exposed); see the PluginInfo::capabilities and build_plugin_linker docs.
        let toml = r#"
name = "legacy"
description = "No capabilities declared"
version = "1.0.0"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert!(info.capabilities.is_none());
    }

    #[test]
    fn parse_capabilities_full() {
        let toml = r#"
name = "ritrovo_importer"
description = "Reference importer"
version = "1.0.0"

[capabilities]
host_interfaces = ["db", "logging", "item-api"]
db_tables = ["importer_jobs", "importer_state"]
raw_sql = true
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert_eq!(caps.host_interfaces, vec!["db", "logging", "item-api"]);
        assert_eq!(caps.db_tables, vec!["importer_jobs", "importer_state"]);
        assert!(caps.raw_sql);
    }

    #[test]
    fn parse_capabilities_partial_defaults() {
        // An empty [capabilities] table is distinct from an absent one:
        // Some(default) — declared, but granting nothing and raw_sql off.
        let toml = r#"
name = "locked_down"
description = "Declares capabilities but requests nothing"
version = "1.0.0"

[capabilities]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info
            .capabilities
            .expect("empty table still deserializes to Some");
        assert!(caps.host_interfaces.is_empty());
        assert!(caps.db_tables.is_empty());
        assert!(!caps.raw_sql);
    }

    #[test]
    fn http_max_transfer_parses_and_defaults_none() {
        // Declared value round-trips as-declared (the kernel clamp lives in
        // CompiledPlugin::http_max_transfer, not the parser); absent → None.
        let declared = r#"
name = "streamer"
description = "Declares a streaming ceiling"
version = "1.0.0"

[capabilities]
host_interfaces = ["http"]
http_max_transfer = 4194304
"#;
        let info = PluginInfo::parse_str(declared, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert_eq!(caps.http_max_transfer, Some(4_194_304));

        let omitted = r#"
name = "plain"
description = "No streaming ceiling declared"
version = "1.0.0"

[capabilities]
host_interfaces = ["http"]
"#;
        let info = PluginInfo::parse_str(omitted, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert_eq!(caps.http_max_transfer, None);
    }

    fn with_site_tables(db_tables: &str, site_tables: &str) -> Result<PluginInfo> {
        let toml = format!(
            "name = \"notes\"\ndescription = \"d\"\nversion = \"1.0.0\"\n\n\
             [capabilities]\nhost_interfaces = [\"db\"]\n\
             db_tables = {db_tables}\nsite_tables = {site_tables}\n"
        );
        PluginInfo::parse_str(&toml, Path::new("test.toml"))
    }

    #[test]
    fn site_tables_parse_and_default_empty() {
        let info = with_site_tables(r#"["notes", "tags"]"#, r#"["notes"]"#).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert_eq!(caps.site_tables, vec!["notes"]);

        let info = PluginInfo::parse_str(
            "name = \"n\"\ndescription = \"d\"\nversion = \"1.0.0\"\n[capabilities]\n",
            Path::new("test.toml"),
        )
        .unwrap();
        assert!(info.capabilities.unwrap().site_tables.is_empty());
    }

    #[test]
    fn a_site_table_must_be_a_declared_plugin_table() {
        for (db_tables, site_tables, why) in [
            (r#"["notes"]"#, r#"["tags"]"#, "not in db_tables"),
            (
                r#"["notes; drop"]"#,
                r#"["notes; drop"]"#,
                "not an identifier",
            ),
            (r#"["item"]"#, r#"["item"]"#, "a kernel per site table"),
            (
                r#"["group_type"]"#,
                r#"["group_type"]"#,
                "a kernel table that names its site",
            ),
            (
                r#"["tool_invocation"]"#,
                r#"["tool_invocation"]"#,
                "a network only table",
            ),
            (r#"["users"]"#, r#"["users"]"#, "a protected table"),
            (
                r#"["Item"]"#,
                r#"["Item"]"#,
                "a kernel table spelled in capitals, which PostgreSQL folds to item",
            ),
            (r#"["Notes"]"#, r#"["Notes"]"#, "not lowercase"),
        ] {
            assert!(
                with_site_tables(db_tables, site_tables).is_err(),
                "{site_tables} must be refused: {why}"
            );
        }
        // A plugin's own table that holds site content, trigger stamped
        // since hosted tenancy part 10, may be declared.
        assert!(with_site_tables(r#"["book_page"]"#, r#"["book_page"]"#).is_ok());
    }

    #[test]
    fn raw_sql_defaults_false_when_omitted() {
        let toml = r#"
name = "reader"
description = "Structured DB only"
version = "1.0.0"

[capabilities]
host_interfaces = ["db"]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert!(!caps.raw_sql);
        assert!(caps.db_tables.is_empty());
    }

    /// The background grant is deny-by-default, like every other manifest
    /// capability: a plugin that says nothing gets nothing.
    #[test]
    fn item_background_defaults_false_when_omitted() {
        let toml = r#"
name = "reader"
description = "Reads items on a request path"
version = "1.0.0"

[capabilities]
host_interfaces = ["item-api"]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert!(
            !caps.item_background,
            "a plugin that did not ask for background item access must not have it"
        );
    }

    /// And it parses when declared, independently of `ai_background`: the two
    /// are separate grants on the same plane, and a plugin may hold either.
    #[test]
    fn item_background_parses_and_is_independent_of_ai_background() {
        let toml = r#"
name = "importer"
description = "Writes items from cron"
version = "1.0.0"

[capabilities]
host_interfaces = ["item-api"]
item_background = true
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert!(caps.item_background);
        assert!(
            !caps.ai_background,
            "declaring one background grant must not confer the other"
        );
    }

    #[test]
    fn reject_unknown_host_interface() {
        let toml = r#"
name = "typo"
description = "Misspelled interface"
version = "1.0.0"

[capabilities]
host_interfaces = ["db", "not-a-real-interface"]
"#;

        let result = PluginInfo::parse_str(toml, Path::new("test.toml"));
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("unknown host interface")
        );
    }

    fn slot_manifest(extra: &str, ifaces: &str) -> String {
        format!(
            r#"
name = "pm"
description = "d"
version = "0.1.0"
api_version = "0.106"
{extra}
[taps]
implements = ["tap_slot_mail_transport"]
[capabilities]
host_interfaces = [{ifaces}]
"#
        )
    }

    #[test]
    fn a_plugin_may_offer_a_slot_it_implements() {
        let src = slot_manifest("[slots]\nprovides = [\"mail.transport\"]\n", "\"http\"");
        // `[slots]` must come after top level keys, so put it last.
        let src = src.replace("[slots]\nprovides = [\"mail.transport\"]\n", "")
            + "[slots]\nprovides = [\"mail.transport\"]\n";
        let info = PluginInfo::parse_str(&src, Path::new("pm.info.toml")).unwrap();
        assert_eq!(info.slots.provides, vec!["mail.transport"]);
    }

    #[test]
    fn a_plugin_offering_a_slot_and_the_mail_interface_is_refused() {
        let src =
            slot_manifest("", "\"http\", \"mail\"") + "[slots]\nprovides = [\"mail.transport\"]\n";
        let e = PluginInfo::parse_str(&src, Path::new("pm.info.toml")).unwrap_err();
        assert!(format!("{e:#}").contains("'mail' host interface"), "{e:#}");
    }

    #[test]
    fn an_unknown_slot_or_a_missing_tap_is_refused() {
        let src = slot_manifest("", "\"http\"") + "[slots]\nprovides = [\"mail.nothing\"]\n";
        assert!(PluginInfo::parse_str(&src, Path::new("pm.info.toml")).is_err());
        let src = "name=\"pm\"\ndescription=\"d\"\nversion=\"0.1.0\"\napi_version=\"0.106\"\n[slots]\nprovides=[\"mail.transport\"]\n";
        let e = PluginInfo::parse_str(src, Path::new("pm.info.toml")).unwrap_err();
        assert!(format!("{e:#}").contains("does not implement"), "{e:#}");
    }

    fn geo_manifest(ifaces: &str, slots: &str) -> String {
        format!(
            r#"
name = "geo"
description = "d"
version = "0.1.0"
api_version = "0.107"
[taps]
implements = ["tap_slot_geo_geocode"]
[capabilities]
host_interfaces = [{ifaces}]
{slots}
"#
        )
    }

    #[test]
    fn a_geocoder_declares_its_minimum_interval() {
        let src = geo_manifest(
            "\"http\", \"variables\"",
            "[slots]\nprovides = [\"geo.geocode\"]\n[slots.min_interval_ms]\n\"geo.geocode\" = 1000\n",
        );
        let info = PluginInfo::parse_str(&src, Path::new("geo.info.toml")).unwrap();
        assert_eq!(info.slots.min_interval_ms["geo.geocode"], 1000);
    }

    #[test]
    fn a_geocoder_may_not_declare_db_or_mail() {
        for bad in ["db", "mail"] {
            let src = geo_manifest(
                &format!("\"http\", \"{bad}\""),
                "[slots]\nprovides = [\"geo.geocode\"]\n",
            );
            let e = PluginInfo::parse_str(&src, Path::new("geo.info.toml")).unwrap_err();
            assert!(
                format!("{e:#}").contains(&format!("'{bad}' host interface")),
                "{e:#}"
            );
        }
    }

    #[test]
    fn a_minimum_interval_needs_the_slot_and_a_sane_value() {
        let unoffered = geo_manifest(
            "\"http\"",
            "[slots]\nprovides = []\n[slots.min_interval_ms]\n\"geo.geocode\" = 1000\n",
        );
        assert!(PluginInfo::parse_str(&unoffered, Path::new("g.info.toml")).is_err());
        let huge = geo_manifest(
            "\"http\"",
            "[slots]\nprovides = [\"geo.geocode\"]\n[slots.min_interval_ms]\n\"geo.geocode\" = 99999999\n",
        );
        assert!(PluginInfo::parse_str(&huge, Path::new("g.info.toml")).is_err());
    }

    #[test]
    fn all_known_host_interfaces_accepted() {
        // Every name in KNOWN_HOST_INTERFACES must validate (guards the WIT-sync list).
        let list = KNOWN_HOST_INTERFACES
            .iter()
            .map(|i| format!("\"{i}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let toml = format!(
            r#"
name = "everything"
description = "Imports all host interfaces"
version = "1.0.0"

[capabilities]
host_interfaces = [{list}]
"#
        );

        let info = PluginInfo::parse_str(&toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert_eq!(caps.host_interfaces.len(), KNOWN_HOST_INTERFACES.len());
    }

    #[test]
    fn capabilities_round_trip_through_serde() {
        // Round-trip the parsed manifest through a serde value to confirm the
        // capabilities shape survives serialization symmetrically.
        let toml = r#"
name = "rt"
description = "round trip"
version = "1.0.0"

[capabilities]
host_interfaces = ["db", "crypto-api"]
db_tables = ["rt_table"]
raw_sql = false
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.as_ref().expect("capabilities present");
        let json = serde_json::to_string(caps).expect("serialize");
        let back: serde_json::Value = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back["host_interfaces"][0], "db");
        assert_eq!(back["host_interfaces"][1], "crypto-api");
        assert_eq!(back["db_tables"][0], "rt_table");
        assert_eq!(back["raw_sql"], false);
    }

    #[test]
    fn parse_public_functions_present() {
        // FR-4a callee consent gate: a plugin lists its invocable exports.
        let toml = r#"
name = "ritrovo_notify"
description = "Notification dispatcher"
version = "1.0.0"

[capabilities]
host_interfaces = ["db", "logging"]
public_functions = ["enqueue_digest", "render_badge"]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert_eq!(
            caps.public_functions,
            vec!["enqueue_digest", "render_badge"]
        );
    }

    #[test]
    fn public_functions_defaults_empty_when_omitted() {
        // Deny-by-default: a [capabilities] table without public_functions exposes
        // no invocable surface.
        let toml = r#"
name = "private"
description = "Declares capabilities but publishes no functions"
version = "1.0.0"

[capabilities]
host_interfaces = ["db"]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.expect("capabilities present");
        assert!(caps.public_functions.is_empty());
    }

    #[test]
    fn public_functions_absent_when_no_capabilities_table() {
        // capabilities: None ⇒ no invocable surface (treated as deny for invoke).
        let toml = r#"
name = "legacy"
description = "No capabilities declared"
version = "1.0.0"
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        assert!(info.capabilities.is_none());
    }

    #[test]
    fn public_functions_round_trip_through_serde() {
        let toml = r#"
name = "rt"
description = "round trip"
version = "1.0.0"

[capabilities]
public_functions = ["alpha", "beta"]
"#;

        let info = PluginInfo::parse_str(toml, Path::new("test.toml")).unwrap();
        let caps = info.capabilities.as_ref().expect("capabilities present");
        let json = serde_json::to_string(caps).expect("serialize");
        let back: serde_json::Value = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back["public_functions"][0], "alpha");
        assert_eq!(back["public_functions"][1], "beta");
    }
}
