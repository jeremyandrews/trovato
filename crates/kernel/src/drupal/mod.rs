//! The Drupal migrator, part (a): structure from Drupal config.
//!
//! `trovato drupal extract` reads a Drupal 10 or 11 database, read only, and
//! writes the config files `trovato config import` already accepts, plus a
//! report of everything it did not map. The existing loaders do the writing;
//! nothing here touches the Trovato database.
//!
//! This lives in the kernel as a module rather than a new crate because it is
//! one command over types the kernel already owns (`ItemType`, `Category`,
//! `TextFormat`, the role permission list), and a crate of its own would have
//! to depend on the whole kernel for them. Later parts add content, files,
//! users and more, behind the same [`Source`] trait.
//!
//! Design record: `docs/design/drupal-migrator.md`.

pub mod field_types;
pub mod ids;
pub mod php;
pub mod report;
pub mod source;
pub mod structure;

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};

pub use report::Report;
pub use source::{PgSource, Source};

use ids::IdSpace;
use report::ReportBuilder;
use structure::Configs;

/// Config name prefixes the structure half reads.
const PREFIXES: &[&str] = &[
    "node.type.",
    "field.storage.",
    "field.field.",
    "taxonomy.vocabulary.",
    "user.role.",
    "filter.format.",
    "comment.type.",
    "media.type.",
    "paragraphs.paragraphs_type.",
];

/// The entity types this command writes config files for.
const OWNED_ENTITIES: &[&str] = &["text_format", "role", "item_type", "category"];

/// Read every config object the structure half needs.
async fn read_configs<S: Source>(source: &S) -> Result<Configs> {
    let mut configs = Configs::new();
    for row in source.config_rows(PREFIXES).await? {
        let value = php::unserialize_config(&row.name, &row.data).map_err(anyhow::Error::msg)?;
        configs.insert(row.name, value);
    }
    Ok(configs)
}

/// One config file ready to write: its name and its text.
pub(crate) fn render_yaml<T: serde::Serialize>(
    entity: &str,
    id: &str,
    value: &T,
) -> Result<(String, String)> {
    // The id comes from the source, so it must be one plain path component.
    let safe = !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'));
    anyhow::ensure!(safe, "{entity} id {id:?} is not usable as a file name");
    let text = serde_yml::to_string(value).with_context(|| format!("serializing {entity} {id}"))?;
    Ok((format!("{entity}.{id}.yml"), text))
}

/// Extract the structure of the Drupal site behind `source` into `out`.
///
/// Writes `<out>/config/*.yml`, `<out>/report.json` and `<out>/report.md`. Files
/// an earlier run wrote for entities that no longer exist are removed after
/// the new ones are written; other files in `<out>/config` are left alone.
pub async fn extract<S: Source>(source: &S, out: &Path, site_key: &str) -> Result<Report> {
    let configs = read_configs(source).await?;
    let ids = IdSpace::new(site_key);
    let mut builder = ReportBuilder::default();
    let built = structure::build(&configs, &ids, &mut builder);

    // Render everything before touching the destination, so a failure leaves
    // the previous output whole.
    let mut files = Vec::new();
    for format in &built.text_formats {
        files.push(render_yaml("text_format", &format.format, format)?);
    }
    for role in &built.roles {
        files.push(render_yaml("role", &role.id.to_string(), role)?);
    }
    for item_type in &built.item_types {
        files.push(render_yaml("item_type", &item_type.type_name, item_type)?);
    }
    for category in &built.categories {
        files.push(render_yaml("category", &category.id, category)?);
    }

    let config_dir = out.join("config");
    std::fs::create_dir_all(&config_dir)
        .with_context(|| format!("creating {}", config_dir.display()))?;
    for (name, text) in &files {
        std::fs::write(config_dir.join(name), text).with_context(|| format!("writing {name}"))?;
    }
    // Remove only what an earlier run of this command wrote and this one did
    // not: files named for the entities it emits. Other files are not its own.
    let written: BTreeSet<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for entry in std::fs::read_dir(&config_dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let owned = OWNED_ENTITIES
            .iter()
            .any(|e| name.strip_prefix(e).is_some_and(|r| r.starts_with('.')));
        if owned && name.ends_with(".yml") && !written.contains(name) {
            std::fs::remove_file(&path)?;
        }
    }

    let report = builder.build(site_key);
    std::fs::write(out.join("report.json"), report.to_json())?;
    std::fs::write(out.join("report.md"), report.to_markdown())?;
    Ok(report)
}
