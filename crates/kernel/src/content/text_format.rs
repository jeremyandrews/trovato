//! Stored text formats (B108).
//!
//! A text format says how text a user wrote is cleaned before it is shown. The
//! three the kernel ships (`plain_text`, `filtered_html`, `full_html`) were
//! defined in code; they are rows of the `text_format` table now, seeded by a
//! migration with exactly what the code defined, and a site may change which
//! tags a format allows or add formats of its own at `/admin/config/formats`.
//!
//! Rendering is synchronous and happens in many places that hold no database
//! pool, so the formats live in a process-wide registry: loaded when the
//! server's state is built, reloaded after a save here and on every other
//! server through the `TextFormats` cache generation. Until it is loaded (a
//! unit test, a command line process) the registry holds the built-in
//! definitions, which are the same as the seeded rows.
//!
//! Who may use a format is the permission `use <format>`, as it always was;
//! `plain_text` is open to everyone.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::filter::{
    AttributeDecl, ConfiguredHtmlFilter, FilterPipeline, FilteredHtmlFilter, HtmlEscapeFilter,
    MarkdownFilter, NewlineFilter, TrustedHtmlFilter, UrlFilter,
};
use crate::cache::reload::ReloadOrder;

/// The format every user may use, and the fallback for an unknown one.
pub const PLAIN_TEXT: &str = "plain_text";

/// The formats the kernel ships, which cannot be deleted.
pub const BUILT_IN: [&str; 4] = ["plain_text", "filtered_html", "full_html", "markdown"];

/// Tags a format may never allow: ammonia removes their content whatever the
/// allow list says, and refuses a list that names them.
pub const FORBIDDEN_TAGS: [&str; 2] = ["script", "style"];

/// How a format cleans text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterKind {
    /// Escape every character HTML gives meaning to.
    Escape,
    /// Keep only the allowed tags and attributes.
    Html,
    /// Trusted rich HTML, cleaned by a fixed, permissive ammonia allowlist
    /// ([`super::TrustedHtmlFilter`]): never rendered raw, whatever wrote it.
    None,
    /// Markdown, rendered by the kernel's one Markdown renderer and cleaned
    /// by [`super::Policy::Markdown`] (added by B297c).
    Markdown,
}

impl FilterKind {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            FilterKind::Escape => "escape",
            FilterKind::Html => "html",
            FilterKind::None => "none",
            FilterKind::Markdown => "markdown",
        }
    }

    /// Parse a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "escape" => Some(FilterKind::Escape),
            "html" => Some(FilterKind::Html),
            "none" => Some(FilterKind::None),
            "markdown" => Some(FilterKind::Markdown),
            _ => None,
        }
    }

    /// What an administrator reads.
    pub fn label(self) -> &'static str {
        match self {
            FilterKind::Escape => "Escape all HTML",
            FilterKind::Html => "Limit to allowed tags",
            FilterKind::None => "Trusted HTML (scripts and event handlers removed)",
            FilterKind::Markdown => "Markdown",
        }
    }
}

/// One text format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextFormat {
    /// Machine name, `[a-z][a-z0-9_]*`.
    pub format: String,
    /// What editors read in the format selector.
    pub name: String,
    /// Lighter formats are listed first.
    #[serde(default)]
    pub weight: i32,
    pub filter: FilterKind,
    /// For [`FilterKind::Html`]: the tags kept.
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    /// For [`FilterKind::Html`]: the attributes kept, by tag.
    #[serde(default)]
    pub allowed_attributes: BTreeMap<String, Vec<String>>,
    /// Turn line breaks into `<br>`.
    #[serde(default)]
    pub convert_newlines: bool,
    /// Link bare `http(s)://` URLs.
    #[serde(default)]
    pub convert_urls: bool,
}

impl TextFormat {
    /// Whether this is one of the formats the kernel ships.
    pub fn is_built_in(&self) -> bool {
        BUILT_IN.contains(&self.format.as_str())
    }

    /// The permission that grants it, or `None` for `plain_text`, which
    /// everyone may use.
    pub fn permission(&self) -> Option<String> {
        permission_for(&self.format)
    }

    /// The pipeline that applies it.
    pub fn pipeline(&self) -> FilterPipeline {
        let mut pipeline = FilterPipeline::new();
        pipeline = match self.filter {
            FilterKind::Escape => pipeline.add(HtmlEscapeFilter),
            FilterKind::Html => pipeline.add(ConfiguredHtmlFilter::new(
                &self.allowed_tags,
                &self.allowed_attributes,
            )),
            FilterKind::None => pipeline.add(TrustedHtmlFilter),
            FilterKind::Markdown => pipeline.add(MarkdownFilter),
        };
        if self.convert_newlines {
            pipeline = pipeline.add(NewlineFilter);
        }
        if self.convert_urls {
            pipeline = pipeline.add(UrlFilter);
        }
        pipeline
    }
}

/// The permission that grants `format`; `None` for `plain_text`.
///
/// A format made before its name was reserved ([`is_reserved`]) has a
/// permission of its own that nothing else is: holding `use ai` never lets
/// anyone write a format named `ai`. No role holds it until it is granted.
pub fn permission_for(format: &str) -> Option<String> {
    if format == PLAIN_TEXT {
        None
    } else if is_reserved(format) {
        Some(format!("use text format {format}"))
    } else {
        Some(format!("use {format}"))
    }
}

/// Whether `use <format>` is the name of another permission of the kernel's
/// (`use ai`, `use stages`), so no new format may take the name.
pub fn is_reserved(format: &str) -> bool {
    use crate::models::role::{KERNEL_PERMISSIONS, NETWORK_ONLY_PERMISSIONS};
    let permission = format!("use {format}");
    !BUILT_IN.contains(&format)
        && (KERNEL_PERMISSIONS.contains(&permission.as_str())
            || NETWORK_ONLY_PERMISSIONS.contains(&permission.as_str()))
}

/// What a person is told of a reserved name.
pub const RESERVED_NAME: &str = "This machine name is taken by a permission. Choose another.";

/// The formats as the kernel defined them in code before they were stored:
/// what the migration seeds, and what the registry holds until it is loaded.
pub fn built_in() -> Vec<TextFormat> {
    let (tags, attributes) = FilteredHtmlFilter::seeded();
    vec![
        TextFormat {
            format: "filtered_html".to_string(),
            name: "Filtered HTML".to_string(),
            weight: 0,
            filter: FilterKind::Html,
            allowed_tags: tags,
            allowed_attributes: attributes,
            convert_newlines: false,
            convert_urls: true,
        },
        TextFormat {
            format: "full_html".to_string(),
            name: "Full HTML".to_string(),
            weight: 1,
            filter: FilterKind::None,
            allowed_tags: Vec::new(),
            allowed_attributes: BTreeMap::new(),
            convert_newlines: false,
            convert_urls: false,
        },
        TextFormat {
            format: "plain_text".to_string(),
            name: "Plain Text".to_string(),
            weight: 2,
            filter: FilterKind::Escape,
            allowed_tags: Vec::new(),
            allowed_attributes: BTreeMap::new(),
            convert_newlines: true,
            convert_urls: false,
        },
        TextFormat {
            format: "markdown".to_string(),
            name: "Markdown".to_string(),
            weight: 3,
            filter: FilterKind::Markdown,
            allowed_tags: Vec::new(),
            allowed_attributes: BTreeMap::new(),
            convert_newlines: false,
            convert_urls: false,
        },
    ]
}

// =============================================================================
// The registry
// =============================================================================

/// What the process holds: the network's formats, and for each site that owns
/// any, the set it sees (the network's and its own, sorted), built once when
/// the formats load so a render does no work to resolve them.
struct Registry {
    network: Arc<Vec<TextFormat>>,
    own: HashMap<Uuid, Vec<TextFormat>>,
    by_site: HashMap<Uuid, Arc<Vec<TextFormat>>>,
}

impl Registry {
    fn new(network: Arc<Vec<TextFormat>>, own: HashMap<Uuid, Vec<TextFormat>>) -> Self {
        let by_site = own
            .iter()
            .map(|(site, own)| {
                let mut all: Vec<TextFormat> = network.iter().cloned().collect();
                all.extend(own.iter().cloned());
                (*site, Arc::new(sorted(all)))
            })
            .collect();
        Self {
            network,
            own,
            by_site,
        }
    }
}

static REGISTRY: LazyLock<RwLock<Registry>> = LazyLock::new(|| {
    RwLock::new(Registry {
        network: Arc::new(sorted(built_in())),
        own: HashMap::new(),
        by_site: HashMap::new(),
    })
});

fn sorted(mut formats: Vec<TextFormat>) -> Vec<TextFormat> {
    formats.sort_by(|a, b| a.weight.cmp(&b.weight).then_with(|| a.name.cmp(&b.name)));
    formats
}

/// Every format the request sees, lightest first: the network's, and on a
/// site's own host the site's own with them. From memory, never a query.
pub fn all() -> Arc<Vec<TextFormat>> {
    let guard = match REGISTRY.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    crate::tenant_scope::site_host_tenant()
        .and_then(|site| guard.by_site.get(&site).cloned())
        .unwrap_or_else(|| guard.network.clone())
}

/// One format by machine name, among those the request sees.
pub fn get(format: &str) -> Option<TextFormat> {
    all().iter().find(|f| f.format == format).cloned()
}

/// Whether `format` is a format of the network, whatever the request's site.
pub fn is_network_format(format: &str) -> bool {
    let guard = match REGISTRY.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.network.iter().any(|f| f.format == format)
}

/// Whether `site` owns a format named `format` (a `use <format>` permission on
/// that site's roles is then one a site role may hold).
pub fn site_owns(site: Uuid, format: &str) -> bool {
    let guard = match REGISTRY.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard
        .own
        .get(&site)
        .is_some_and(|own| own.iter().any(|f| f.format == format))
}

/// Replace every site's own formats the registry holds.
pub fn replace_site_owned(own: HashMap<Uuid, Vec<TextFormat>>) {
    let mut guard = match REGISTRY.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Registry::new(guard.network.clone(), own);
}

/// Load the stored formats into the registry: the network's, and every
/// site's own. An empty network table (a database the migration has not
/// reached) leaves the built-in definitions in place. Of two
/// reloads at once the one begun last wins; a failed read changes nothing.
pub async fn reload(pool: &PgPool) -> Result<()> {
    static ORDER: ReloadOrder = ReloadOrder::new();
    let read = async {
        let network = list_network(pool).await?;
        let own = list_site_owned(pool).await?;
        let network = if network.is_empty() {
            match REGISTRY.read() {
                Ok(guard) => guard.network.clone(),
                Err(poisoned) => poisoned.into_inner().network.clone(),
            }
        } else {
            Arc::new(sorted(network))
        };
        Ok(Registry::new(network, own))
    };
    ORDER
        .run(read, |next| {
            let mut held = match REGISTRY.write() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            std::mem::replace(&mut *held, next)
        })
        .await
}

// =============================================================================
// Storage
// =============================================================================

#[derive(sqlx::FromRow)]
struct Row {
    format: String,
    name: String,
    weight: i32,
    filter: String,
    allowed_tags: serde_json::Value,
    allowed_attributes: serde_json::Value,
    convert_newlines: bool,
    convert_urls: bool,
}

impl Row {
    fn into_format(self) -> Option<TextFormat> {
        Some(TextFormat {
            format: self.format,
            name: self.name,
            weight: self.weight,
            filter: FilterKind::parse(&self.filter)?,
            allowed_tags: serde_json::from_value(self.allowed_tags).unwrap_or_default(),
            allowed_attributes: serde_json::from_value(self.allowed_attributes).unwrap_or_default(),
            convert_newlines: self.convert_newlines,
            convert_urls: self.convert_urls,
        })
    }
}

const NETWORK_COLS: &str = "format, name, weight, filter, allowed_tags, allowed_attributes, \
     convert_newlines, convert_urls";

/// Every stored format the request sees, lightest first: the network's, and
/// on a site's own host the site's own too.
pub async fn list(pool: &PgPool) -> Result<Vec<TextFormat>> {
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        return list_network(pool).await;
    };
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {NETWORK_COLS} FROM text_format \
         UNION ALL SELECT {NETWORK_COLS} FROM site_text_format WHERE tenant_id = $1 \
         ORDER BY weight, name"
    )))
    .bind(site)
    .fetch_all(pool)
    .await
    .context("failed to list text formats")?;
    Ok(rows.into_iter().filter_map(Row::into_format).collect())
}

/// The network's stored formats alone, lightest first.
pub async fn list_network(pool: &PgPool) -> Result<Vec<TextFormat>> {
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {NETWORK_COLS} FROM text_format ORDER BY weight, name"
    )))
    .fetch_all(pool)
    .await
    .context("failed to list text formats")?;
    Ok(rows.into_iter().filter_map(Row::into_format).collect())
}

/// Every site's own stored formats, by site.
pub async fn list_site_owned(pool: &PgPool) -> Result<HashMap<Uuid, Vec<TextFormat>>> {
    let rows: Vec<(
        Uuid,
        String,
        String,
        i32,
        String,
        serde_json::Value,
        serde_json::Value,
        bool,
        bool,
    )> = sqlx::query_as(
        "SELECT tenant_id, format, name, weight, filter, allowed_tags, allowed_attributes, \
             convert_newlines, convert_urls FROM site_text_format ORDER BY weight, name",
    )
    .fetch_all(pool)
    .await
    .context("failed to list site text formats")?;
    let mut own: HashMap<Uuid, Vec<TextFormat>> = HashMap::new();
    for (site, format, name, weight, filter, allowed_tags, allowed_attributes, nl, urls) in rows {
        if let Some(format) = (Row {
            format,
            name,
            weight,
            filter,
            allowed_tags,
            allowed_attributes,
            convert_newlines: nl,
            convert_urls: urls,
        })
        .into_format()
        {
            own.entry(site).or_default().push(format);
        }
    }
    Ok(own)
}

/// One stored format: the request's site's own, else the network's.
pub async fn find(pool: &PgPool, format: &str) -> Result<Option<TextFormat>> {
    if let Some(site) = crate::tenant_scope::site_host_tenant() {
        let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {NETWORK_COLS} FROM site_text_format WHERE tenant_id = $1 AND format = $2"
        )))
        .bind(site)
        .bind(format)
        .fetch_optional(pool)
        .await
        .context("failed to load site text format")?;
        if let Some(own) = row.and_then(Row::into_format) {
            return Ok(Some(own));
        }
    }
    let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {NETWORK_COLS} FROM text_format WHERE format = $1"
    )))
    .bind(format)
    .fetch_optional(pool)
    .await
    .context("failed to load text format")?;
    Ok(row.and_then(Row::into_format))
}

/// Insert or update `format`. The caller has validated it ([`validate`]).
///
/// On a site's own host it is the site's own format that is written, and a
/// name the network holds, or a filter that leaves HTML unfiltered, is an
/// error here as the database refuses them whatever writes the row.
pub async fn save(pool: &PgPool, format: &TextFormat) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let site = crate::tenant_scope::site_host_tenant();
    // Asked of every new format, a form's and an import's alike. One that was
    // there before the name was reserved may still be changed.
    if is_reserved(&format.format) && !exists(pool, &format.format, site).await? {
        anyhow::bail!(
            "text format '{}' was not saved: {RESERVED_NAME}",
            format.format
        );
    }
    let sql = match site {
        Some(_) => {
            "INSERT INTO site_text_format (format, name, weight, filter, allowed_tags, \
             allowed_attributes, convert_newlines, convert_urls, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, $10) \
             ON CONFLICT (tenant_id, format) DO UPDATE SET name = EXCLUDED.name, \
             weight = EXCLUDED.weight, filter = EXCLUDED.filter, \
             allowed_tags = EXCLUDED.allowed_tags, \
             allowed_attributes = EXCLUDED.allowed_attributes, \
             convert_newlines = EXCLUDED.convert_newlines, convert_urls = EXCLUDED.convert_urls, \
             changed = EXCLUDED.changed"
        }
        None => {
            "INSERT INTO text_format (format, name, weight, filter, allowed_tags, \
             allowed_attributes, convert_newlines, convert_urls, created, changed) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) \
             ON CONFLICT (format) DO UPDATE SET name = EXCLUDED.name, weight = EXCLUDED.weight, \
             filter = EXCLUDED.filter, allowed_tags = EXCLUDED.allowed_tags, \
             allowed_attributes = EXCLUDED.allowed_attributes, \
             convert_newlines = EXCLUDED.convert_newlines, convert_urls = EXCLUDED.convert_urls, \
             changed = EXCLUDED.changed"
        }
    };
    let mut query = sqlx::query(sql)
        .bind(&format.format)
        .bind(&format.name)
        .bind(format.weight)
        .bind(format.filter.as_str())
        .bind(serde_json::to_value(&format.allowed_tags)?)
        .bind(serde_json::to_value(&format.allowed_attributes)?)
        .bind(format.convert_newlines)
        .bind(format.convert_urls)
        .bind(now);
    if let Some(site) = site {
        query = query.bind(site);
    }
    query
        .execute(pool)
        .await
        .context("failed to save text format")?;
    Ok(())
}

/// Whether `site` (the network for `None`) has a stored format named `format`.
async fn exists(pool: &PgPool, format: &str, site: Option<Uuid>) -> Result<bool> {
    let query = match site {
        Some(site) => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM site_text_format WHERE format = $1 AND tenant_id = $2)",
        )
        .bind(format)
        .bind(site),
        None => sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM text_format WHERE format = $1)")
            .bind(format),
    };
    query
        .fetch_one(pool)
        .await
        .context("failed to look for a text format")
}

/// Delete a format that is not built in; `false` when there was none to
/// delete. Its `use <format>` grants go with it. On a site's own host only the
/// site's own format is deleted, and only that site's roles lose the grant.
pub async fn delete(pool: &PgPool, format: &str) -> Result<bool> {
    if BUILT_IN.contains(&format) {
        anyhow::bail!("the {format} text format is built in and cannot be deleted");
    }
    let site = crate::tenant_scope::site_host_tenant();
    let mut tx = pool.begin().await?;
    let done = match site {
        Some(site) => {
            sqlx::query("DELETE FROM site_text_format WHERE tenant_id = $1 AND format = $2")
                .bind(site)
                .bind(format)
                .execute(&mut *tx)
                .await
        }
        None => {
            sqlx::query("DELETE FROM text_format WHERE format = $1")
                .bind(format)
                .execute(&mut *tx)
                .await
        }
    }
    .context("failed to delete text format")?;
    if let Some(permission) = permission_for(format) {
        match site {
            Some(site) => {
                sqlx::query(
                    "DELETE FROM role_permissions WHERE permission = $1 \
                     AND role_id IN (SELECT id FROM roles WHERE tenant_id = $2)",
                )
                .bind(permission)
                .bind(site)
                .execute(&mut *tx)
                .await
            }
            None => {
                sqlx::query("DELETE FROM role_permissions WHERE permission = $1")
                    .bind(permission)
                    .execute(&mut *tx)
                    .await
            }
        }
        .context("failed to revoke the deleted format's permission")?;
    }
    tx.commit().await?;
    Ok(done.rows_affected() > 0)
}

/// Make the registry here and on every other server match the table: reload
/// it now, then bump the generation the other servers watch.
pub async fn changed(pool: &PgPool) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload text formats after a change");
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::TextFormats);
    crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
}

/// Every problem with `format`, as `(field, message)`; empty when it may be
/// saved. `existing` is the stored version, for a built-in format whose filter
/// may not change.
pub fn validate(format: &TextFormat, existing: Option<&TextFormat>) -> Vec<(&'static str, String)> {
    let mut problems = Vec::new();
    let machine_ok = format
        .format
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
        && format
            .format
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && format.format.len() <= 64;
    if !machine_ok {
        problems.push((
            "format",
            "The machine name must start with a lowercase letter and use only lowercase \
             letters, digits and underscores (at most 64)."
                .to_string(),
        ));
    }
    if format.name.trim().is_empty() {
        problems.push(("name", "Name is required.".to_string()));
    }
    // On a site's own host: never the unfiltered kind, and never a name the
    // network holds (the database refuses both whatever writes the row).
    if crate::tenant_scope::site_host_tenant().is_some() {
        if format.filter == FilterKind::None {
            problems.push((
                "filter",
                "A site's format cannot leave HTML unfiltered; that is the network's alone."
                    .to_string(),
            ));
        }
        if existing.is_none() && is_reserved(&format.format) {
            problems.push(("format", RESERVED_NAME.to_string()));
        }
        if existing.is_none() && is_network_format(&format.format) {
            problems.push((
                "format",
                "A network format already has this machine name.".to_string(),
            ));
        }
    }
    if let Some(existing) = existing
        && existing.is_built_in()
        && existing.filter != format.filter
    {
        problems.push((
            "filter",
            format!(
                "The filter of the built-in {} format cannot be changed.",
                existing.format
            ),
        ));
    }
    if format.filter == FilterKind::Html {
        if format.allowed_tags.is_empty() {
            problems.push((
                "allowed_tags",
                "A format that limits HTML needs at least one allowed tag.".to_string(),
            ));
        }
        for tag in &format.allowed_tags {
            if !is_name(tag) {
                problems.push(("allowed_tags", format!("'{tag}' is not a tag name.")));
            } else if FORBIDDEN_TAGS.contains(&tag.as_str()) {
                problems.push((
                    "allowed_tags",
                    format!("<{tag}> can never be allowed: its content is always removed."),
                ));
            }
        }
        for (tag, attrs) in &format.allowed_attributes {
            if !format.allowed_tags.contains(tag) {
                problems.push((
                    "allowed_attributes",
                    format!("Attributes are listed for <{tag}>, which is not an allowed tag."),
                ));
            }
            let mut seen: Vec<String> = Vec::new();
            for declared in attrs {
                let decl = match AttributeDecl::parse(declared) {
                    Ok(decl) => decl,
                    Err(message) => {
                        problems.push(("allowed_attributes", message));
                        continue;
                    }
                };
                let attr = decl.name.as_str();
                if decl.to_string() != *declared {
                    problems.push((
                        "allowed_attributes",
                        format!("Write '{declared}' as {decl}."),
                    ));
                }
                if seen.iter().any(|s| s == attr) {
                    problems.push((
                        "allowed_attributes",
                        format!("Declare {attr} once on <{tag}>: list {attr} once on <{tag}>."),
                    ));
                }
                seen.push(decl.name.clone());
                if !is_name(attr) {
                    problems.push((
                        "allowed_attributes",
                        format!("'{attr}' is not an attribute name."),
                    ));
                } else if attr.starts_with("on") || attr == "style" {
                    problems.push((
                        "allowed_attributes",
                        format!("The {attr} attribute can never be allowed."),
                    ));
                } else if tag == "a" && attr == "rel" {
                    problems.push((
                        "allowed_attributes",
                        "rel on <a> is set by the filter itself (noopener noreferrer).".to_string(),
                    ));
                }
            }
        }
    }
    problems
}

fn is_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Parse the allowed tags as an administrator types them: `<p> <a> em, strong`.
pub fn parse_tags(input: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for token in input.split(|c: char| c.is_whitespace() || c == ',') {
        let tag = token
            .trim_matches(|c| c == '<' || c == '>' || c == '/')
            .to_ascii_lowercase();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// The allowed tags as the form shows them.
pub fn format_tags(tags: &[String]) -> String {
    tags.iter()
        .map(|t| format!("<{t}>"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse allowed attributes, one tag per line: `a: href title target`.
pub fn parse_attributes(input: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in input.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((tag, attrs)) = line.split_once(':') else {
            return Err(format!(
                "'{line}' is not of the form tag: attribute attribute …"
            ));
        };
        let tag = tag
            .trim()
            .trim_matches(|c| c == '<' || c == '>')
            .to_ascii_lowercase();
        let entry = map.entry(tag).or_default();
        for token in split_declarations(attrs)? {
            // One that does not parse stays as typed, for `validate` to refuse.
            let attr = AttributeDecl::parse(&token).map_or(token, |d| d.to_string());
            if !entry.contains(&attr) {
                entry.push(attr);
            }
        }
    }
    map.retain(|_, attrs| !attrs.is_empty());
    Ok(map)
}

/// Split `attrs` at whitespace and commas outside double quotes, so a quoted
/// list of values stays one declaration.
fn split_declarations(attrs: &str) -> Result<Vec<String>, String> {
    let (mut tokens, mut current, mut quoted) = (Vec::new(), String::new(), false);
    for c in attrs.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            c if !quoted && (c.is_whitespace() || c == ',') => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if quoted {
        return Err(format!("'{attrs}' has a quote that is never closed."));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

/// The allowed attributes as the form shows them.
pub fn format_attributes(attributes: &BTreeMap<String, Vec<String>>) -> String {
    attributes
        .iter()
        .map(|(tag, attrs)| format!("{tag}: {}", attrs.join(" ")))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The inputs the built-in formats must render exactly as the code
    /// pipelines did.
    pub(crate) const CORPUS: &[&str] = &[
        "plain words",
        "line one\nline two",
        "<p>Hi</p><script>alert(1)</script>",
        r#"<a href="https://example.com" onclick="x()" rel="me">link</a>"#,
        r#"<img src="/a.png" alt="A" style="x" width="3">"#,
        "Visit https://example.com/path?q=1 today",
        r#"<table><tr><td colspan="2" class="c">x</td></tr></table>"#,
        "<b>bold</b> & 'quotes' \"double\"",
        r#"<a href="javascript:alert(1)">bad</a>"#,
        "<h2>Title</h2><iframe src=x></iframe><u>u</u>",
    ];

    #[test]
    fn no_text_formats_permission_is_another_permission_of_the_kernels() {
        for name in ["ai", "stages"] {
            assert!(is_reserved(name), "{name}");
            assert_eq!(
                permission_for(name),
                Some(format!("use text format {name}")),
                "one that has the name already grants nothing else"
            );
        }
        for name in ["filtered_html", "full_html", "plain_text", "ai_notes"] {
            assert!(!is_reserved(name), "{name}");
        }
        assert_eq!(permission_for("ai_notes").as_deref(), Some("use ai_notes"));
    }

    #[test]
    fn the_built_in_definitions_render_as_the_code_pipelines_did() {
        let built = built_in();
        let by = |name: &str| built.iter().find(|f| f.format == name).unwrap().pipeline();
        for input in CORPUS {
            assert_eq!(
                by("plain_text").process(input),
                FilterPipeline::plain_text().process(input)
            );
            assert_eq!(
                by("filtered_html").process(input),
                FilterPipeline::filtered_html().process(input),
                "{input}"
            );
            assert_eq!(
                by("full_html").process(input),
                FilterPipeline::full_html().process(input)
            );
        }
    }

    #[test]
    fn tags_and_attributes_parse_as_typed() {
        assert_eq!(
            parse_tags("<p> <a>, em  STRONG </b>"),
            vec!["p", "a", "em", "strong", "b"]
        );
        assert_eq!(format_tags(&parse_tags("p a")), "<p> <a>");
        let attrs = parse_attributes("a: href title\n<img>: src, alt\n\n").unwrap();
        assert_eq!(attrs["a"], vec!["href", "title"]);
        assert_eq!(attrs["img"], vec!["src", "alt"]);
        assert_eq!(format_attributes(&attrs), "a: href title\nimg: src alt");
        assert!(parse_attributes("a href").is_err());
    }

    #[test]
    fn attribute_value_lists_round_trip_canonically() {
        let attrs = parse_attributes(
            "code: class=\"language-*  hljs hljs\", title\nspan: class=\"hljs-*\"",
        )
        .unwrap();
        assert_eq!(attrs["code"], vec![r#"class="language-* hljs""#, "title"]);
        assert_eq!(
            format_attributes(&attrs),
            "code: class=\"language-* hljs\" title\nspan: class=\"hljs-*\""
        );
        assert_eq!(parse_attributes(&format_attributes(&attrs)).unwrap(), attrs);
        assert!(parse_attributes(r#"code: class="a b"#).is_err());
    }

    #[test]
    fn validation_refuses_malformed_value_lists_with_what_to_type_instead() {
        let cases = [
            (r#"code: class class="a""#, "list class once on <code>"),
            (r#"code: class="a" class="b""#, "list class once on <code>"),
            (r#"code: class="""#, "write class alone"),
            (r#"code: class="*""#, "write class alone"),
            (r#"code: class="a*b""#, "only at the end"),
            (r#"code: class="*a""#, "only at the end"),
            (r#"code: class="a<b""#, "quote"),
            (r#"code: style="color:red""#, "style attribute can never"),
            (r#"code: onclick="x""#, "onclick attribute can never"),
        ];
        for (input, message) in cases {
            let mut format = built_in()
                .into_iter()
                .find(|f| f.format == "filtered_html")
                .unwrap();
            format.allowed_attributes = parse_attributes(input).unwrap();
            let problems: Vec<String> = validate(&format, None)
                .into_iter()
                .map(|(_, m)| m)
                .collect();
            assert!(
                problems.iter().any(|m| m.contains(message)),
                "{input}: {problems:?}"
            );
        }
    }

    #[test]
    fn validation_refuses_a_declaration_that_is_not_stored_canonically() {
        let mut format = built_in()
            .into_iter()
            .find(|f| f.format == "filtered_html")
            .unwrap();
        format.allowed_attributes = std::collections::BTreeMap::from([(
            "code".to_string(),
            vec![r#"class = "a a""#.to_string()],
        )]);
        let problems: Vec<String> = validate(&format, None)
            .into_iter()
            .map(|(_, m)| m)
            .collect();
        assert!(
            problems.iter().any(|m| m.contains(r#"as class="a""#)),
            "{problems:?}"
        );
    }
    #[test]
    fn the_seeded_filtered_html_declares_the_highlighting_classes() {
        let seeded = built_in()
            .into_iter()
            .find(|f| f.format == "filtered_html")
            .unwrap();
        assert!(validate(&seeded, None).is_empty());
        assert_eq!(
            seeded.allowed_attributes["code"],
            vec![r#"class="language-* hljs""#]
        );
        assert_eq!(
            seeded.allowed_attributes["pre"],
            vec![r#"class="language-*""#]
        );
        assert_eq!(seeded.allowed_attributes["span"], vec![r#"class="hljs-*""#]);
        assert!(seeded.allowed_tags.iter().any(|t| t == "div"));
        assert!(!seeded.allowed_attributes.contains_key("div"));
    }
    #[test]
    fn validation_refuses_dangerous_or_malformed_formats() {
        let mut format = built_in()
            .into_iter()
            .find(|f| f.format == "filtered_html")
            .unwrap();
        assert!(validate(&format, None).is_empty());
        format.allowed_tags.push("script".to_string());
        format
            .allowed_attributes
            .insert("p".to_string(), vec!["onclick".to_string()]);
        format
            .allowed_attributes
            .insert("a".to_string(), vec!["rel".to_string()]);
        format
            .allowed_attributes
            .insert("blink".to_string(), vec!["x".to_string()]);
        let problems: Vec<String> = validate(&format, None)
            .into_iter()
            .map(|(_, m)| m)
            .collect();
        assert!(
            problems.iter().any(|m| m.contains("<script>")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|m| m.contains("onclick")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|m| m.contains("rel on <a>")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|m| m.contains("<blink>")),
            "{problems:?}"
        );

        let stored = built_in()
            .into_iter()
            .find(|f| f.format == "full_html")
            .unwrap();
        let mut changed = stored.clone();
        changed.filter = FilterKind::Escape;
        assert!(
            !validate(&changed, Some(&stored)).is_empty(),
            "a built-in filter is fixed"
        );

        let mut bad_name = stored;
        bad_name.format = "Bad Name".to_string();
        assert!(
            validate(&bad_name, None)
                .iter()
                .any(|(f, _)| *f == "format")
        );
    }

    #[test]
    fn plain_text_needs_no_permission() {
        assert_eq!(permission_for("plain_text"), None);
        assert_eq!(
            permission_for("filtered_html").as_deref(),
            Some("use filtered_html")
        );
    }
}
