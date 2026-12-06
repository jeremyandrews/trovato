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

/// Read every config object the structure half needs.
async fn read_configs<S: Source>(source: &S) -> Result<Configs> {
    let mut configs = Configs::new();
    for prefix in PREFIXES {
        for row in source.config_rows(prefix).await? {
            let value =
                php::unserialize_config(&row.name, &row.data).map_err(anyhow::Error::msg)?;
            configs.insert(row.name, value);
        }
    }
    Ok(configs)
}

fn write_yaml<T: serde::Serialize>(dir: &Path, entity: &str, id: &str, value: &T) -> Result<()> {
    let text = serde_yml::to_string(value).with_context(|| format!("serializing {entity} {id}"))?;
    std::fs::write(dir.join(format!("{entity}.{id}.yml")), text)
        .with_context(|| format!("writing {entity}.{id}.yml"))
}

/// Extract the structure of the Drupal site behind `source` into `out`.
///
/// Writes `<out>/config/*.yml`, `<out>/report.json` and `<out>/report.md`. The
/// `*.yml` files already in `<out>/config` are removed first, so a rerun leaves
/// exactly the files this run wrote.
pub async fn extract<S: Source>(source: &S, out: &Path, site_key: &str) -> Result<Report> {
    let configs = read_configs(source).await?;
    let ids = IdSpace::new(site_key);
    let mut builder = ReportBuilder::default();
    let built = structure::build(&configs, &ids, &mut builder);

    let config_dir = out.join("config");
    std::fs::create_dir_all(&config_dir)
        .with_context(|| format!("creating {}", config_dir.display()))?;
    for entry in std::fs::read_dir(&config_dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "yml") {
            std::fs::remove_file(&path)?;
        }
    }
    for format in &built.text_formats {
        write_yaml(&config_dir, "text_format", &format.format, format)?;
    }
    for role in &built.roles {
        write_yaml(&config_dir, "role", &role.id.to_string(), role)?;
    }
    for item_type in &built.item_types {
        write_yaml(&config_dir, "item_type", &item_type.type_name, item_type)?;
    }
    for category in &built.categories {
        write_yaml(&config_dir, "category", &category.id, category)?;
    }

    let report = builder.build(site_key);
    std::fs::write(out.join("report.json"), report.to_json())?;
    std::fs::write(out.join("report.md"), report.to_markdown())?;
    Ok(report)
}
