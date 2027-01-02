//! Per-plugin database-scoping policy (WASM-2 / D-19, Option A).
//!
//! The kernel confines a plugin's structured database access to an **effective
//! table allowlist** and gates the raw-SQL host functions behind a declared
//! capability. Both are derived once at plugin load from the plugin's manifest
//! (`[capabilities]`) and its migration SQL, cached on
//! [`crate::plugin::CompiledPlugin`], and threaded into
//! [`crate::plugin::PluginState`] so the `db` host functions
//! (`crates/kernel/src/host/db.rs`) can enforce them per call.
//!
//! # Effective table allowlist (D-19 §1)
//!
//! ```text
//! allowlist = ({ tables the plugin's own migrations CREATE }
//!           ∪ { explicit db_tables in the manifest })
//!           ∖ { closed tables }
//! ```
//!
//! # The tables closed to every plugin
//!
//! A plugin has its own tables. It has none of the kernel's: every table and
//! view the kernel's migrations make ([`super::kernel_tables`]), and every name
//! the server keeps for itself (`pg_...`, `_sqlx...`, `information_schema`), is
//! closed in structured calls and in raw SQL ([`DbPolicy::is_closed`]). Data the
//! kernel holds is reached through the host interface made for it. The only way
//! past that is one entry of `EXCEPTIONS`: one plugin, one table, to read or
//! to write, with the reason beside it. Another plugin's table is not closed by
//! this rule: a structured call needs it declared, raw SQL does not.
//!
//! A manifest that declares a closed table without an exception is refused at
//! load (`refuse_closed_declarations`). A migration that says `CREATE TABLE
//! IF NOT EXISTS` with a kernel table's name still runs, because a table can
//! move from a plugin to the kernel and the plugin's old migration must not
//! break; it opens nothing.
//!
//! # The protected-table floor
//!
//! The first two sets are both written by the plugin, so on their own they are
//! a request, not a limit: a manifest saying `db_tables = ["users"]` put the
//! users table in reach of a structured `select`, and a plugin migration
//! reading `CREATE TABLE IF NOT EXISTS users` was taken as owning the table the
//! kernel had already created. [`is_protected_table`] is the floor underneath
//! them — the credential, authorization and plugin-control tables, refused
//! whatever the plugin declares, and refused to raw SQL as well. No exception
//! opens one of these to raw SQL.
//!
//! Migration-owned tables are parsed from the `CREATE TABLE` statements in the
//! plugin's declared `migrations/*.sql` files ([`extract_created_tables`],
//! handling `IF NOT EXISTS`, schema qualifiers, and quoted identifiers). The
//! manifest `db_tables` list is the explicit extension for tables a plugin
//! touches but does not own through its own migrations.
//!
//! # Raw SQL (D-19 §3)
//!
//! `query-raw` / `execute-raw` are gated on the declared `raw_sql = true`
//! capability, and they are parsed. [`crate::host::sql_guard`] parses each
//! statement with the PostgreSQL dialect and judges the whole tree, not its
//! first keyword: `query-raw` takes a read and nothing else, `execute-raw`
//! takes one INSERT, UPDATE or DELETE and nothing else, neither may name a
//! table closed to the plugin, and `query-raw` runs in a transaction the server
//! opens `READ ONLY`.
//!
//! Raw SQL is still a declared trust grant, and a narrower one than it was
//! rather than a closed one. A plugin holding `raw_sql` can read and write any
//! other plugin's table this floor does not protect, so the capability
//! remains the thing an administrator audits before installing a plugin. The
//! parser and the read-only transaction close the paths that were reachable
//! *past* that grant — writing through `query-raw`, running DDL through
//! `execute-raw`, changing the session every later kernel query on that pooled
//! connection runs under. A per-plugin database role, with its own `GRANT`s,
//! remains the stronger answer and stays a post-1.0 option: it would make the
//! database the only authority instead of the second one.
//!
//! # Deny semantics (D-19 §4)
//!
//! `capabilities: None` yields an empty allowlist with `raw_sql = false` — deny.
//! In practice such a plugin never reaches these functions anyway: the WASM-1
//! per-plugin linker refuses to link the `db` interface for a plugin that does
//! not declare it. The allowlist check is the **second gate** for plugins that DO
//! declare `db`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use tracing::{debug, warn};

use super::info_parser::PluginInfo;
use super::kernel_tables::{bare_name, is_kernel_table, is_reserved_name};
use super::names;

/// Declarative error prefix for a structured call to a table outside the
/// plugin's effective allowlist (WASM-2 / D-19 §5). Frozen surface — worded once.
///
/// Follows the frozen-invoke-vocabulary style (kebab prefix, colon, detail; see
/// the error constants in `crate::host::plugin_api`). The full message is
/// `table-not-declared: <table> (plugin <name>)`. The `db` host functions cross
/// the WASM ABI as a numeric code
/// ([`trovato_sdk::host_errors::ERR_TABLE_NOT_DECLARED`]); this string is the
/// stable, human-auditable rendering logged host-side and asserted by tests.
pub const TABLE_NOT_DECLARED: &str = "table-not-declared";

/// Declarative error prefix for a raw-SQL host call (`query-raw` / `execute-raw`)
/// made without the declared `raw_sql` capability (WASM-2 / D-19 §5). Frozen
/// surface — worded once.
///
/// The full message is `raw-sql-not-declared: <plugin>`. Crosses the ABI as
/// [`trovato_sdk::host_errors::ERR_RAW_SQL_NOT_DECLARED`].
pub const RAW_SQL_NOT_DECLARED: &str = "raw-sql-not-declared";

/// Matches a `CREATE TABLE [IF NOT EXISTS] [schema.]name` header, capturing the
/// (optionally schema-qualified, optionally quoted) table identifier.
///
/// Group 1 is the first identifier (the table when unqualified, or the schema
/// when qualified); group 2, when present, is the table after a `.` qualifier.
///
/// # Panics
///
/// Panics if the hard-coded regex literal is invalid (impossible in practice).
#[allow(clippy::expect_used)]
static CREATE_TABLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\bcreate\s+table\s+(?:if\s+not\s+exists\s+)?("[^"]+"|[A-Za-z_][A-Za-z0-9_$]*)(?:\s*\.\s*("[^"]+"|[A-Za-z_][A-Za-z0-9_$]*))?"#,
    )
    .expect("valid CREATE TABLE regex literal")
});

/// Extract the table names created by a plugin migration's SQL.
///
/// Scans for `CREATE TABLE` statements — handling `IF NOT EXISTS`, schema
/// qualifiers (`schema.table` → `table`), and double-quoted identifiers
/// (`"My Table"` → `My Table`). Names are returned verbatim (no case folding);
/// all Trovato tables are lowercase snake_case by convention, and structured
/// host calls are constrained to `[A-Za-z_][A-Za-z0-9_]*` identifiers, so a
/// quoted/qualified oddity in a migration cannot be reached by a structured call
/// regardless.
pub fn extract_created_tables(sql: &str) -> Vec<String> {
    let mut tables = Vec::new();
    for caps in CREATE_TABLE_RE.captures_iter(sql) {
        // Schema-qualified: group 2 is the table; otherwise group 1 is.
        let raw = caps.get(2).or_else(|| caps.get(1));
        if let Some(m) = raw {
            let name = m.as_str().trim().trim_matches('"');
            if !name.is_empty() {
                tables.push(name.to_string());
            }
        }
    }
    tables
}

/// Declarative error prefix for a call to a table closed to the plugin,
/// whatever its manifest or migrations claim. Frozen surface.
///
/// The full message is `table-protected: <table> (plugin <name>)`. It crosses
/// the ABI as the same [`trovato_sdk::host_errors::ERR_TABLE_NOT_DECLARED`] an
/// undeclared table returns — the plugin learns it may not have the table
/// either way, and the host log says which rule refused it.
pub const TABLE_PROTECTED: &str = "table-protected";

/// Tables no plugin may reach through any `db` host function, whatever its
/// manifest or its migrations say, and that no entry of `EXCEPTIONS` opens to
/// raw SQL.
///
/// Every kernel table is closed to plugins ([`super::kernel_tables`]); these are
/// the ones that hold secrets or grants, and the plugins' own tables that do.
///
/// The effective allowlist above is built from what a plugin declares, and a
/// plugin declares its own manifest, so before this list there was no floor:
/// `db_tables = ["users"]` put the users table in reach of structured `select`,
/// and a plugin migration reading `CREATE TABLE IF NOT EXISTS users` was taken
/// as owning the table the kernel had already created. The allowlist answers
/// "what did this plugin ask for"; this list answers "what is not on offer".
///
/// What is on it: the credential and authorization tables (accounts, roles,
/// permission grants, API tokens, every kind of reset, verification and
/// recovery token, passkeys), the audit trail that would record tampering with
/// them, the tables that decide which plugins run and which migrations have
/// been applied, the form-state cache (it holds the server side of a form,
/// including fields the user was never shown), the tenant grant, and the two
/// plugin-owned tables that hold secrets of their own: `oauth_client` and
/// `webhook`.
///
/// `user_mail_preference` is on it because each row's `token` is the
/// credential an unsubscribe link carries: a plugin that could read the table
/// could opt any member out of any plugin's mail, and one that could write it
/// could resubscribe a member who said no.
///
/// `site_config` is on it, and that one is a behaviour change for raw SQL.
/// The table used to hold the SMTP password, which `/admin/config/site` wrote
/// in the clear; that form and its keys are gone (SMTP is configured in the
/// environment only), but the table is still every site setting at once, and
/// what a plugin may read of it goes through the kernel, not raw SQL. The one
/// shipped plugin that reads the table, `trovato_ai`, is refused; see
/// `UPGRADING.md`.
const PROTECTED_TABLES: &[&str] = &[
    "_sqlx_migrations",
    "account_audit_key",
    // Sealed AI provider keys (B607): neither the key nor its sealed form
    // ever leaves the kernel.
    "ai_provider_key",
    "pending_file_erasure",
    "api_tokens",
    "email_verification_tokens",
    "form_state_cache",
    // Queued imports (B458): a row here is an import the server runs as the
    // operator, with the migration power of choosing ids and dates.
    "import_job",
    // Queued text messages (B318): a row is a billable send the caps never
    // counted, and holds other plugins' recipients and bodies. A plugin
    // reaches the queue through the `message` host interface.
    "message_outbox",
    "oauth_client",
    // The OAuth clients that introduced themselves, what each person let them
    // do and the sign ins under it (B419g): a row written here is a grant.
    "oauth_consent",
    "oauth_registered_client",
    "oauth_token_family",
    "password_reset_tokens",
    "plugin_migration",
    "plugin_permission",
    "plugin_status",
    // Which plugins each site runs, and how each is offered to sites (hosted
    // tenancy part 10): the operator's and the site owner's to change, never
    // a plugin's.
    "plugin_site_policy",
    "plugin_tenant",
    "recovery_codes",
    "recovery_email_challenges",
    "role_permissions",
    "roles",
    // Every owner's timers (B278): a plugin reaches its own through the
    // `timer` host interface, never another owner's.
    "scheduled_timer",
    "security_audit_log",
    "site_config",
    // What a site serves under `/static/` (BG85h): a row names any object of
    // the file store, whoever's it is.
    "site_static_file",
    "tenant_domain",
    "user_roles",
    "user_mail_preference",
    "user_tenant",
    // Who holds which role on which site (hosted tenancy part 8): a write
    // here is a grant.
    "user_tenant_role",
    "user_recovery_codes",
    "user_totp",
    "users",
    "webauthn_credentials",
    "webhook",
];

/// What a plugin may do with a table that is otherwise closed to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TableAccess {
    /// Name it in a read: a `SELECT`, or the reading part of a write.
    Read,
    /// Change its rows, and read them.
    Write,
}

impl std::fmt::Display for TableAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read => "reads",
            Self::Write => "writes",
        })
    }
}

/// The single tables opened to a single plugin: `(plugin, table, access)`.
///
/// This is the only way a plugin reaches a table that is closed to plugins, so
/// each entry says why the host interfaces do not serve. An entry goes when its
/// plugin stops needing it. A table of `PROTECTED_TABLES` listed here is opened
/// to structured calls only, never to raw SQL.
///
/// A plugin's own table that moves to the kernel becomes closed the day the
/// kernel's migration makes it: the change that moves it either gives the
/// plugin an entry here or takes the table out of its manifest.
pub(crate) const EXCEPTIONS: &[(&str, &str, TableAccess)] = &[
    // An outline is `book_page` joined to `item` for the titles, whole and in
    // order, before the viewer's access is applied; `item-api` reads one item a
    // call and drops the pages the viewer may not see, which the cycle check
    // needs.
    (names::BOOK, "item", TableAccess::Read),
    // "Convert existing" selects the items whose File field holds a document
    // not converted yet: an anti join with `doc_ingest_status` on a JSON value
    // that `item-api` and `query` cannot express.
    (names::DOC_INGEST, "item", TableAccess::Read),
    // The admin page offers every content type's File and long text fields. No
    // host interface lists content types with their fields.
    (names::DOC_INGEST, "item_type", TableAccess::Read),
    // A group's content page counts and pages its content in the order it was
    // added. `group-api` has no call that lists a group's content.
    (names::GROUPS, "group_relationship", TableAccess::Read),
    // A due date is claimed by one statement that tests it and removes it, so
    // that two cron runs never publish twice and an editor's later change wins.
    // `item-api` has no conditional write.
    (names::SCHEDULED_PUBLISHING, "item", TableAccess::Write),
    // `tap_cron` reports how many items wait to be indexed. No host interface
    // answers that.
    (names::SEARCH, "search_index_queue", TableAccess::Read),
    // The other parts of a series are found by the value of a field, whatever
    // the viewer may see, and then put to `visible-items`.
    (names::SERIES, "item", TableAccess::Read),
    // The embeddings and the record of each item's last try are written by this
    // plugin alone; the kernel only ranks by them.
    (names::SEMANTIC, "item_embeddings", TableAccess::Write),
    (names::SEMANTIC, "item_embed_status", TableAccess::Write),
    // The redirects plugin's table, the kernel's since BG15w. The plugin keeps
    // it under `[config] tables`, so `config export` and `config import`
    // carry its rows (every column, new ones included) on the plugin's word
    // as before. The plugin itself makes no `db` call: it holds no host
    // interface.
    (names::REDIRECTS, "redirect", TableAccess::Write),
    // The plugin's own table, on the floor above for its signing secrets: it
    // reads its endpoint rows to sign a delivery. Structured calls only.
    (names::WEBHOOKS, "webhook", TableAccess::Write),
    // The Ritrovo conference importer, built by `scripts/ci-build-plugins.sh`
    // from its own repository at a pinned commit. It finds conferences by a
    // field that names their source and merges topics into them in SQL, and
    // reads the topics' tags and the length of its own queue.
    (names::RITROVO_IMPORTER, "item", TableAccess::Write),
    (names::RITROVO_IMPORTER, "category_tag", TableAccess::Read),
    (names::RITROVO_IMPORTER, "plugin_queue", TableAccess::Read),
    // Test plugins. `test_db_batch` is the name `plugin_db_batch_test` gives
    // its probe: a batch that writes a kernel table whose cache must clear.
    (names::TEST_DB_BATCH, "lens_config", TableAccess::Write),
    // Whether a tag's row is there when its tap runs: a tag item's (BG11 part
    // 13), or a workflow stage's, which stays a row of `category_tag`.
    (names::TEST_LIFECYCLE_TAPS, "item", TableAccess::Read),
    (
        names::TEST_LIFECYCLE_TAPS,
        "category_tag",
        TableAccess::Read,
    ),
    // A raw write to `item`, which the search index then hears of.
    (names::TEST_SEARCH_ENQUEUE, "item", TableAccess::Write),
    // The isolation tests: structured calls and raw SQL over kernel tables that
    // hold each site's rows, on a site's own host.
    (names::TEST_SITE_TABLES, "comment", TableAccess::Write),
    (
        names::TEST_SITE_TABLES,
        "group_relationship",
        TableAccess::Read,
    ),
    (names::TEST_SITE_TABLES, "group_stats", TableAccess::Read),
    (names::TEST_SITE_TABLES, "group_type", TableAccess::Write),
    (names::TEST_SITE_TABLES, "item", TableAccess::Write),
    (
        names::TEST_SITE_TABLES,
        "search_index_queue",
        TableAccess::Read,
    ),
    (names::TEST_SITE_TABLES, "url_alias", TableAccess::Write),
];

/// The kernel's views that any plugin may read, by declaring them as it did the
/// table of that name before the kernel had it. `item_translation` was a table
/// of the content translation plugin, and the plugin guide says to join it for
/// a list in another language. It shows what is published, on Live, and takes
/// no write.
const OPEN_TO_READ: &[&str] = &["item_translation"];

/// What a plugin does instead of using a closed table.
pub(crate) const INSTEAD: &str = "use the host interface for that data instead (`item-api` or \
     `query` for content, `user-api` for accounts, `variables` for settings, `queue`, `mail`, \
     `timer`, `group-api`, `vocabulary`, `vote`), as docs/plugin-capabilities.md describes";

/// Whether `table` is closed to a plugin with no exception for it: the
/// kernel's, a name the server keeps for itself, or on the protected floor.
fn closed_by_default(table: &str) -> bool {
    is_protected_table(table) || is_reserved_name(table) || is_kernel_table(table)
}

/// What `plugin` may do with a closed `table`, when `EXCEPTIONS` or
/// `OPEN_TO_READ` lists it.
fn exception(plugin: &str, table: &str) -> Option<TableAccess> {
    let bare = bare_name(table);
    EXCEPTIONS
        .iter()
        .find(|(p, t, _)| *p == plugin && bare.eq_ignore_ascii_case(t))
        .map(|(_, _, access)| *access)
        .or_else(|| {
            OPEN_TO_READ
                .iter()
                .any(|open| bare.eq_ignore_ascii_case(open))
                .then_some(TableAccess::Read)
        })
}

/// Refuse a manifest that asks for a table closed to its plugin, under
/// `db_tables` or `[config] tables`.
///
/// A config table is read and written by the config export and import on the
/// plugin's word, so it must be the plugin's own; a protected table of a
/// plugin's (`oauth_client`) is one its owner declares there.
///
/// # Errors
///
/// Names the plugin, the table and what to do.
pub(crate) fn refuse_closed_declarations(info: &PluginInfo) -> anyhow::Result<()> {
    let kernels = |table: &str| is_kernel_table(table) || is_reserved_name(table);
    let refuse = |table: &str, key: &str| {
        let whose = if kernels(table) {
            "a table of the kernel or the database server"
        } else {
            "a table that holds another plugin's secrets"
        };
        anyhow::bail!(
            "plugin '{}' declares '{table}' in {key}, which is {whose} and closed to plugins. \
             Remove it from the manifest and {INSTEAD}.",
            info.name
        )
    };
    if let Some(caps) = &info.capabilities {
        if let Some(table) = caps
            .db_tables
            .iter()
            .find(|t| closed_by_default(t) && exception(&info.name, t).is_none())
        {
            return refuse(table, "db_tables");
        }
        // A table is made per site by the kernel's own DDL, so it must be the
        // plugin's own: an exception does not cover it.
        if let Some(table) = caps.site_tables.iter().find(|t| closed_by_default(t)) {
            return refuse(table, "site_tables");
        }
    }
    if let Some(table) = info
        .config
        .tables
        .iter()
        .find(|t| kernels(t) && exception(&info.name, t) != Some(TableAccess::Write))
    {
        return refuse(table, "[config] tables");
    }
    Ok(())
}

/// Is this table off limits to every plugin?
///
/// Compares the bare table name, case-insensitively, with any quoting and any
/// schema qualifier stripped: `"Users"`, `public.users` and `users` are one
/// table, and a check that only matched the last spelling would be no check.
pub fn is_protected_table(table: &str) -> bool {
    let bare = bare_name(table);
    PROTECTED_TABLES
        .iter()
        .any(|p| bare.eq_ignore_ascii_case(p))
}

/// The database-scoping policy enforced against one plugin's `db` host calls.
///
/// Built once at load ([`DbPolicy::derive`]); cheap to clone into per-request
/// state (small `HashSet` of table names). See the module docs for the derivation
/// rule.
#[derive(Debug, Clone, Default)]
pub struct DbPolicy {
    /// Plugin machine name, used only to render error detail.
    plugin: String,
    /// Effective table allowlist: migration-owned ∪ manifest `db_tables`.
    tables: HashSet<String>,
    /// Whether the plugin declared `raw_sql = true` (gates `query-raw` /
    /// `execute-raw`).
    raw_sql: bool,
    /// The tables the plugin declares per site (`site_tables`, BG54a).
    site_tables: HashSet<String>,
    /// The closed tables opened to this plugin (`EXCEPTIONS`), lower case.
    exceptions: HashMap<String, TableAccess>,
}

impl DbPolicy {
    /// The plugin this policy belongs to.
    pub fn plugin_name(&self) -> &str {
        &self.plugin
    }

    /// Construct a policy from explicit parts (derivation and tests).
    pub(crate) fn from_parts(
        plugin: impl Into<String>,
        tables: impl IntoIterator<Item = String>,
        raw_sql: bool,
    ) -> Self {
        let plugin = plugin.into();
        let own = EXCEPTIONS
            .iter()
            .filter(|(p, _, _)| *p == plugin)
            .map(|(_, table, access)| ((*table).to_string(), *access));
        let exceptions = OPEN_TO_READ
            .iter()
            .map(|table| ((*table).to_string(), TableAccess::Read))
            .chain(own)
            .collect();
        Self {
            plugin,
            tables: tables.into_iter().collect(),
            raw_sql,
            site_tables: HashSet::new(),
            exceptions,
        }
    }

    /// This policy with `table` opened as an entry of `EXCEPTIONS` would, for
    /// a unit test of something else over a kernel table.
    #[cfg(test)]
    pub(crate) fn opening(mut self, table: &str, access: TableAccess) -> Self {
        self.exceptions.insert(table.to_ascii_lowercase(), access);
        self
    }

    /// Whether the plugin declares `table` per site (`site_tables`).
    pub fn declares_site_table(&self, table: &str) -> bool {
        self.site_tables.contains(table)
    }

    /// Derive the effective policy from a plugin's manifest and migration SQL.
    ///
    /// Reads each declared migration file relative to `plugin_dir`, unions the
    /// `CREATE TABLE` names with the manifest's explicit `db_tables`, and carries
    /// the `raw_sql` flag. A missing or unreadable migration file is skipped here
    /// (the migration runner reports it at apply time — see
    /// [`crate::plugin::migration::run_plugin_migrations`]); this keeps plugin
    /// load resilient when a compiled-artifact tree lacks the migration sources.
    pub fn derive(info: &PluginInfo, plugin_dir: &Path) -> Self {
        let mut tables: HashSet<String> = HashSet::new();

        // Migration-owned tables.
        for file in &info.migrations.files {
            let path = plugin_dir.join(file);
            match std::fs::read_to_string(&path) {
                Ok(sql) => tables.extend(extract_created_tables(&sql)),
                Err(e) => debug!(
                    plugin = %info.name,
                    file = %file,
                    error = %e,
                    "migration file unreadable while deriving db allowlist; skipping",
                ),
            }
        }

        // Manifest additions.
        let raw_sql = info.capabilities.as_ref().is_some_and(|c| c.raw_sql);
        if let Some(caps) = &info.capabilities {
            tables.extend(caps.db_tables.iter().cloned());
        }

        // Drop anything closed before it is ever an allowlist entry. A manifest
        // that declares one does not parse, so what is left is a migration that
        // says `CREATE TABLE IF NOT EXISTS` for a table the kernel has: one
        // that moved there, or a mistake, and either is worth a line at load.
        tables.retain(|table| {
            if closed_by_default(table) && exception(&info.name, table).is_none() {
                warn!(
                    plugin = %info.name,
                    table = %table,
                    "a plugin's migration or manifest names a table that is closed to plugins; \
                     the plugin gets no access to it",
                );
                false
            } else {
                true
            }
        });

        let mut policy = Self::from_parts(info.name.clone(), tables, raw_sql);
        if let Some(caps) = &info.capabilities {
            policy.site_tables = caps
                .site_tables
                .iter()
                .map(|table| table.to_ascii_lowercase())
                .collect();
            // Every plugin's declarations are every plugin's rule: a table
            // one plugin declares per site is scoped whichever plugin
            // reaches it, and refused to raw SQL on a site host.
            crate::tenant_scope::declare_plugin_site_tables(&caps.site_tables);
        }
        policy
    }

    /// Whether using `table` as `access` is closed to this plugin: a kernel
    /// table, a name the server keeps for itself or a protected table, with no
    /// entry of `EXCEPTIONS` that covers it. Raw SQL asks only this, and of a
    /// protected table it does not ask at all.
    pub fn is_closed(&self, table: &str, access: TableAccess) -> bool {
        closed_by_default(table)
            && self
                .exceptions
                .get(&bare_name(table).to_ascii_lowercase())
                .is_none_or(|open| *open < access)
    }

    /// Enforce the structured-call table allowlist for a call that writes
    /// `table`, or may.
    ///
    /// `Ok(())` if `table` is in the effective allowlist and not closed;
    /// otherwise `Err` with the frozen [`TABLE_PROTECTED`] or
    /// [`TABLE_NOT_DECLARED`] message.
    pub fn check_table(&self, table: &str) -> Result<(), String> {
        self.check_access(table, TableAccess::Write)
    }

    /// [`Self::check_table`] for a call that uses `table` as `access`.
    pub fn check_access(&self, table: &str, access: TableAccess) -> Result<(), String> {
        // What is closed comes first and does not consult the allowlist: the
        // allowlist is built from what the plugin declared, so asking it about
        // a closed table would be asking the plugin.
        if self.is_closed(table, access) {
            return Err(format!(
                "{TABLE_PROTECTED}: {table} (plugin {})",
                self.plugin
            ));
        }
        if self.tables.contains(table) {
            Ok(())
        } else {
            Err(format!(
                "{TABLE_NOT_DECLARED}: {table} (plugin {})",
                self.plugin
            ))
        }
    }

    /// Check a table a record type is stored in. A gather reads a record type's
    /// table for any viewer, so an exception made for the plugin's own calls
    /// does not cover it.
    pub fn check_record_table(&self, table: &str) -> Result<(), String> {
        if closed_by_default(table) {
            return Err(format!(
                "{TABLE_PROTECTED}: {table} (plugin {})",
                self.plugin
            ));
        }
        self.check_table(table)
    }

    /// Enforce the raw-SQL gate.
    ///
    /// `Ok(())` if the plugin declared `raw_sql = true`; otherwise `Err` with the
    /// frozen [`RAW_SQL_NOT_DECLARED`] message.
    pub fn check_raw_sql(&self) -> Result<(), String> {
        if self.raw_sql {
            Ok(())
        } else {
            Err(format!("{RAW_SQL_NOT_DECLARED}: {}", self.plugin))
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn extract_plain_create_table() {
        let sql = "CREATE TABLE importer_jobs (id bigint primary key);";
        assert_eq!(extract_created_tables(sql), vec!["importer_jobs"]);
    }

    #[test]
    fn extract_if_not_exists() {
        let sql = "create table if not exists pagefind_index_status (id int);";
        assert_eq!(extract_created_tables(sql), vec!["pagefind_index_status"]);
    }

    #[test]
    fn extract_quoted_identifier() {
        let sql = r#"CREATE TABLE "weird table" (id int);"#;
        assert_eq!(extract_created_tables(sql), vec!["weird table"]);
    }

    #[test]
    fn extract_schema_qualified_takes_table_not_schema() {
        let sql = "CREATE TABLE public.events (id int);";
        assert_eq!(extract_created_tables(sql), vec!["events"]);
    }

    #[test]
    fn extract_schema_qualified_quoted() {
        let sql = r#"CREATE TABLE "app"."Devices" (id int);"#;
        assert_eq!(extract_created_tables(sql), vec!["Devices"]);
    }

    #[test]
    fn extract_multiple_statements() {
        let sql = "
            CREATE TABLE alpha (id int);
            INSERT INTO alpha VALUES (1);
            CREATE TABLE IF NOT EXISTS beta (id int);
            CREATE TABLE gamma (id int);
        ";
        assert_eq!(extract_created_tables(sql), vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn extract_ignores_non_create_table() {
        let sql = "CREATE INDEX idx ON alpha (id); ALTER TABLE alpha ADD COLUMN x int;";
        assert!(extract_created_tables(sql).is_empty());
    }

    // ---- the protected-table floor ----

    /// The defect: the allowlist was built from what the plugin declared, so a
    /// manifest naming a kernel credential table put it in reach.
    #[test]
    fn a_manifest_cannot_declare_its_way_into_a_protected_table() {
        let policy = DbPolicy::from_parts("greedy", ["users".to_string()], false);
        assert_eq!(
            policy.check_table("users").unwrap_err(),
            "table-protected: users (plugin greedy)"
        );
    }

    /// The other half of the same defect: a migration saying
    /// `CREATE TABLE IF NOT EXISTS users` succeeds silently against the table
    /// the kernel already created, and was then taken as owning it.
    #[test]
    fn derive_drops_a_protected_table_a_migration_claims() {
        use crate::plugin::info_parser::{MigrationConfig, PluginCapabilities, TapConfig};

        let scratch = tempfile::Builder::new()
            .prefix("trovato_db_policy_protected_claim_")
            .tempdir()
            .expect("a scratch directory");
        let dir = scratch.path().to_path_buf();
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(
            dir.join("migrations/001_claim.sql"),
            "CREATE TABLE IF NOT EXISTS users (id uuid primary key);\n\
             CREATE TABLE mine_only (id int);",
        )
        .unwrap();

        let info = PluginInfo {
            name: "claimant".to_string(),
            description: "d".to_string(),
            version: "1.0.0".to_string(),
            api_version: "0.2".to_string(),
            default_enabled: true,
            dependencies: vec![],
            taps: TapConfig::default(),
            migrations: MigrationConfig {
                files: vec!["migrations/001_claim.sql".to_string()],
                depends_on: vec![],
            },
            capabilities: Some(PluginCapabilities {
                host_interfaces: vec!["db".to_string()],
                db_tables: vec!["roles".to_string()],
                raw_sql: false,
                ai_background: false,
                item_background: false,
                user_directory: false,
                mail_users: false,
                mail_addresses: false,
                http_max_transfer: None,
                site_tables: Vec::new(),
                public_functions: vec![],
            }),
            record_types: vec![],
            slots: Default::default(),
            config: Default::default(),
            vocabulary_owners: Vec::new(),
            item_tap_kinds: Vec::new(),
            access: Default::default(),
        };

        let policy = DbPolicy::derive(&info, &dir);
        assert!(
            policy.check_table("users").is_err(),
            "a migration claim must not confer ownership of a kernel table"
        );
        assert!(
            policy.check_table("roles").is_err(),
            "nor may the manifest declare one"
        );
        assert!(
            policy.check_table("mine_only").is_ok(),
            "the plugin's own table is still its own"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Every name on the floor is refused, so a later edit that drops one from
    /// the list fails here rather than in production.
    #[test]
    fn every_protected_table_is_refused() {
        let policy = DbPolicy::from_parts(
            "greedy",
            PROTECTED_TABLES.iter().map(|t| (*t).to_string()),
            false,
        );
        for table in PROTECTED_TABLES {
            assert!(
                policy.check_table(table).is_err(),
                "{table} must be refused even when declared"
            );
        }
    }

    /// Only the webhooks plugin reaches its own `webhook` table; any other
    /// plugin is refused it even when it declares it.
    #[test]
    fn the_webhooks_plugin_alone_reaches_the_webhook_table() {
        let owner = DbPolicy::from_parts("trovato_webhooks", ["webhook".to_string()], false);
        assert!(owner.check_table("webhook").is_ok());
        let other = DbPolicy::from_parts("greedy", ["webhook".to_string()], false);
        assert!(other.check_table("webhook").is_err());
    }

    /// Quoting, case and a schema qualifier are spellings of one table, so the
    /// check normalises before comparing. A check that only matched `users`
    /// would be no check at all.
    #[test]
    fn protected_match_ignores_case_quoting_and_schema() {
        for spelling in [
            "users",
            "USERS",
            "Users",
            "public.users",
            "\"users\"",
            "public.\"Users\"",
        ] {
            assert!(
                is_protected_table(spelling),
                "{spelling} names the protected users table"
            );
        }
        assert!(!is_protected_table("user_subscriptions"));
        assert!(!is_protected_table("comment"));
        assert!(!is_protected_table("item"));
    }

    /// The floor holds secrets and grants, not every kernel table: these two
    /// can be opened to one plugin by an exception, raw SQL included.
    #[test]
    fn the_tables_shipped_plugins_declare_are_not_protected() {
        for table in [
            "comment",
            "item",
            "book_page",
            "tpa_notes",
            "pagefind_index_status",
        ] {
            assert!(!is_protected_table(table), "{table} must stay reachable");
        }
    }

    #[test]
    fn check_table_allows_listed_and_rejects_others_with_exact_message() {
        let policy = DbPolicy::from_parts("importer", ["importer_jobs".to_string()], false);
        assert!(policy.check_table("importer_jobs").is_ok());
        // An ordinary undeclared table: not on the protected floor, just not
        // this plugin's. `users` used to stand here and now answers with the
        // floor's message instead, which the protected-table tests above pin.
        assert_eq!(
            policy.check_table("exporter_jobs").unwrap_err(),
            "table-not-declared: exporter_jobs (plugin importer)"
        );
        // A kernel table answers as the protected ones do.
        assert_eq!(
            policy.check_table("item").unwrap_err(),
            "table-protected: item (plugin importer)"
        );
    }

    #[test]
    fn check_raw_sql_gate_exact_message() {
        let denied = DbPolicy::from_parts("reader", Vec::<String>::new(), false);
        assert_eq!(
            denied.check_raw_sql().unwrap_err(),
            "raw-sql-not-declared: reader"
        );
        let allowed = DbPolicy::from_parts("importer", Vec::<String>::new(), true);
        assert!(allowed.check_raw_sql().is_ok());
    }

    #[test]
    fn derive_unions_migration_tables_with_manifest_db_tables() {
        use crate::plugin::info_parser::{MigrationConfig, PluginCapabilities, TapConfig};

        let scratch = tempfile::Builder::new()
            .prefix("trovato_db_policy_derive_")
            .tempdir()
            .expect("a scratch directory");
        let dir = scratch.path().to_path_buf();
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(
            dir.join("migrations/001_init.sql"),
            "CREATE TABLE owned_a (id int);\nCREATE TABLE IF NOT EXISTS owned_b (id int);",
        )
        .unwrap();

        let info = PluginInfo {
            name: "sample".to_string(),
            description: "d".to_string(),
            version: "1.0.0".to_string(),
            api_version: "0.2".to_string(),
            default_enabled: true,
            dependencies: vec![],
            taps: TapConfig::default(),
            migrations: MigrationConfig {
                files: vec!["migrations/001_init.sql".to_string()],
                depends_on: vec![],
            },
            capabilities: Some(PluginCapabilities {
                host_interfaces: vec!["db".to_string()],
                db_tables: vec!["shared_c".to_string()],
                raw_sql: true,
                ai_background: false,
                item_background: false,
                user_directory: false,
                mail_users: false,
                mail_addresses: false,
                http_max_transfer: None,
                site_tables: Vec::new(),
                public_functions: vec![],
            }),
            record_types: vec![],
            slots: Default::default(),
            config: Default::default(),
            vocabulary_owners: Vec::new(),
            item_tap_kinds: Vec::new(),
            access: Default::default(),
        };

        let policy = DbPolicy::derive(&info, &dir);
        // Migration-owned even though not in the manifest db_tables.
        assert!(policy.check_table("owned_a").is_ok());
        assert!(policy.check_table("owned_b").is_ok());
        // Manifest-declared, not migration-owned.
        assert!(policy.check_table("shared_c").is_ok());
        // Neither.
        assert!(policy.check_table("nope").is_err());
        // raw_sql carried through.
        assert!(policy.check_raw_sql().is_ok());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn derive_none_capabilities_denies_all() {
        use crate::plugin::info_parser::{MigrationConfig, TapConfig};

        let info = PluginInfo {
            name: "legacy".to_string(),
            description: "d".to_string(),
            version: "1.0.0".to_string(),
            api_version: "0.2".to_string(),
            default_enabled: true,
            dependencies: vec![],
            taps: TapConfig::default(),
            migrations: MigrationConfig::default(),
            capabilities: None,
            record_types: vec![],
            slots: Default::default(),
            config: Default::default(),
            vocabulary_owners: Vec::new(),
            item_tap_kinds: Vec::new(),
            access: Default::default(),
        };
        let policy = DbPolicy::derive(&info, Path::new("/nonexistent"));
        assert!(policy.check_table("anything").is_err());
        assert!(policy.check_raw_sql().is_err());
    }

    /// Each exception opens a table that is otherwise closed, once, so the list
    /// holds nothing that does nothing.
    #[test]
    fn every_exception_opens_one_closed_table_to_one_plugin() {
        let mut seen = HashSet::new();
        for (plugin, table, _) in EXCEPTIONS {
            assert!(closed_by_default(table), "{table} needs no exception");
            assert!(seen.insert((plugin, table)), "{plugin} lists {table} twice");
        }
    }

    #[test]
    fn a_read_exception_opens_no_write_and_no_undeclared_table() {
        let book = DbPolicy::from_parts("trovato_book", ["item".to_string()], false);
        assert!(book.check_access("item", TableAccess::Read).is_ok());
        assert_eq!(
            book.check_table("item").unwrap_err(),
            "table-protected: item (plugin trovato_book)"
        );
        // Not declared: the exception alone gives a structured call nothing.
        let undeclared = DbPolicy::from_parts("trovato_book", Vec::<String>::new(), false);
        assert_eq!(
            undeclared
                .check_access("item", TableAccess::Read)
                .unwrap_err(),
            "table-not-declared: item (plugin trovato_book)"
        );
        assert!(book.check_record_table("item").is_err());
    }
}
