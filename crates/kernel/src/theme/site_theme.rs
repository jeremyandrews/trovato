//! The site theme store (themes part (o1), `docs/design/themes.md`, "The site
//! theme (part (o))"): every site's look is one theme of its own, kept as
//! immutable revisions in `site_theme_revision` with a live pointer in
//! `site_theme_live`, created by the first save of anything about the look.
//!
//! A revision holds the theme's folder as `files`; this part writes only
//! `theme.toml`: the chosen `base`, its settings as `[defaults]`, and the
//! settings last saved under every other theme as `[kept.<machine name>]`.
//! The theme map ([`super::choice`]) is built from each site's live revision.
//!
//! Until the next release contracts them, the `theme_default` and
//! `theme_settings.*` rows of `site_config` are kept in step: a save writes
//! them and its revision in one transaction. A server on the previous release,
//! or a configuration import, writes only the rows, so each map rebuild, and
//! each save before it writes, records as a new revision any site whose rows
//! differ from its live one (`live_rows`, `record`); the first such revision
//! of a site that never saved is the migration of what it had.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::choice::{SETTINGS_PREFIX, ThemeRow};
use super::registry::DEFAULT_THEME_KEY;
use super::settings::SETTINGS_VERSION;

/// The one file of a revision this part writes.
pub const THEME_TOML: &str = "theme.toml";

/// The note of the revision made from what a site had stored before.
pub const CREATED_FROM_EXISTING: &str = "Created from existing settings";

/// The note of a revision recording rows written without one.
pub const IMPORTED: &str = "Imported from settings saved elsewhere";

/// The most revisions a site keeps; a save deletes the oldest past it.
pub const KEEP_REVISIONS: i64 = 200;

/// The most bytes of `files` a site keeps; a save deletes the oldest
/// revisions past it, never the live one.
pub const KEEP_BYTES: i64 = 16 * 1024 * 1024;

/// One saved state of a site's theme, never changed once written.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Revision {
    /// Names this revision across every site.
    pub id: Uuid,
    /// Counts the site's saves from 1.
    pub revision: i64,
    /// When it was saved.
    pub created: chrono::DateTime<chrono::Utc>,
    /// What the save did, in one line.
    pub note: String,
    /// The theme the site chose; `None` follows the network default.
    pub base_theme: Option<String>,
    /// Path in the theme's folder to its text.
    #[sqlx(json)]
    pub files: BTreeMap<String, String>,
    /// SHA-256 of `files` as stored.
    pub sha256: String,
}

/// `tenant`'s live revision, `None` before its first save.
pub async fn live(pool: &sqlx::PgPool, tenant: Uuid) -> anyhow::Result<Option<Revision>> {
    Ok(sqlx::query_as::<_, Revision>(
        "SELECT id, revision, created, note, base_theme, files, sha256 FROM site_theme_revision \
         JOIN site_theme_live USING (tenant_id, revision) WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_optional(pool)
    .await?)
}

/// Revision `id` of `tenant`'s theme; `None` for another site's.
pub async fn revision(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    id: Uuid,
) -> anyhow::Result<Option<Revision>> {
    Ok(sqlx::query_as::<_, Revision>(
        "SELECT id, revision, created, note, base_theme, files, sha256 FROM site_theme_revision \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?)
}

/// What the theme map reads of a site's look: the theme it chose and the
/// `values` it stored for each theme, without a setting holding what TOML
/// cannot (a null, a whole number past `i64`) anywhere: no reader accepts
/// one, so it reads as the theme's default, and a save is never refused for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Look {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    defaults: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    kept: BTreeMap<String, Map<String, Value>>,
}

fn is_look_key(key: &str) -> bool {
    key == DEFAULT_THEME_KEY || key.starts_with(SETTINGS_PREFIX)
}

/// Whether TOML holds `value` exactly. A setting that it does not hold, even
/// in part, is one no reader accepts, so the whole setting is left out:
/// dropping only the part could make it valid.
fn holdable(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Number(n) => !n.is_u64() || n.as_i64().is_some(),
        Value::Object(map) => map.values().all(holdable),
        Value::Array(list) => list.iter().all(holdable),
        _ => true,
    }
}

impl Look {
    /// Each site's look in `rows`. A stored settings value without a
    /// `values` object reads as the theme's defaults, so it is left out.
    fn of_rows<'a>(rows: impl IntoIterator<Item = &'a ThemeRow>) -> HashMap<Uuid, Look> {
        let mut base = HashMap::new();
        let mut settings: HashMap<Uuid, BTreeMap<String, Map<String, Value>>> = HashMap::new();
        for row in rows {
            if row.key == DEFAULT_THEME_KEY {
                base.insert(row.tenant_id, row.value.as_str().map(str::to_string));
            } else if let Some(theme) = row.key.strip_prefix(SETTINGS_PREFIX) {
                let entry = settings.entry(row.tenant_id).or_default();
                if let Some(values) = row.value.get("values").and_then(Value::as_object) {
                    let values = values
                        .iter()
                        .filter(|(_, v)| holdable(v))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    entry.insert(theme.to_string(), values);
                }
            }
        }
        let tenants: HashSet<Uuid> = base.keys().chain(settings.keys()).copied().collect();
        tenants
            .into_iter()
            .map(|tenant| {
                let base = base.remove(&tenant).flatten();
                let mut kept = settings.remove(&tenant).unwrap_or_default();
                let defaults = base.as_ref().and_then(|b| kept.remove(b));
                (
                    tenant,
                    Look {
                        base,
                        defaults,
                        kept,
                    },
                )
            })
            .collect()
    }

    /// The rows [`super::choice::build_map`] reads for this look.
    fn rows(&self, tenant: Uuid) -> Vec<ThemeRow> {
        let settings = |theme: &str, values: &Map<String, Value>| ThemeRow {
            tenant_id: tenant,
            key: format!("{SETTINGS_PREFIX}{theme}"),
            value: serde_json::json!({ "v": SETTINGS_VERSION, "values": values }),
        };
        let mut rows: Vec<ThemeRow> = self
            .kept
            .iter()
            .map(|(theme, values)| settings(theme, values))
            .collect();
        if let Some(base) = &self.base {
            rows.push(ThemeRow {
                tenant_id: tenant,
                key: DEFAULT_THEME_KEY.to_string(),
                value: Value::String(base.clone()),
            });
            if let Some(values) = &self.defaults {
                rows.push(settings(base, values));
            }
        }
        rows
    }

    /// The revision's files: `theme.toml`, refused when it would not read
    /// back as this very look (a number TOML cannot hold), since a look
    /// stored differently would be recorded again on every rebuild.
    fn files(&self) -> anyhow::Result<BTreeMap<String, String>> {
        let text = toml::to_string(self)?;
        let files = BTreeMap::from([(THEME_TOML.to_string(), text)]);
        anyhow::ensure!(
            Look::of_files(&files).as_ref() == Some(self),
            "the look does not survive theme.toml"
        );
        Ok(files)
    }

    fn of_files(files: &BTreeMap<String, String>) -> Option<Look> {
        toml::from_str(files.get(THEME_TOML)?).ok()
    }
}

/// Every site's live look, by site.
async fn live_looks(pool: &sqlx::PgPool) -> anyhow::Result<HashMap<Uuid, Option<Look>>> {
    let rows: Vec<(Uuid, sqlx::types::Json<BTreeMap<String, String>>)> = sqlx::query_as(
        "SELECT tenant_id, files FROM site_theme_revision JOIN site_theme_live \
         USING (tenant_id, revision)",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(tenant, files)| (tenant, Look::of_files(&files)))
        .collect())
}

/// Take the lock every write of `tenant`'s look holds until its transaction
/// ends.
///
/// # Errors
///
/// A statement's failure.
pub(super) async fn lock(conn: &mut sqlx::PgConnection, tenant: Uuid) -> anyhow::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('site_theme:' || $1::text, 0))")
        .bind(tenant)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Record `tenant`'s look as its rows in `site_config` now hold it (`conn`'s
/// view, so a save's own uncommitted rows count) as a new live revision.
/// `note` is a save's; `None` imports rows written without a revision, and
/// records nothing when the live revision already holds them or the site has
/// neither a revision nor a look.
pub(crate) async fn record(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    note: Option<&str>,
) -> anyhow::Result<()> {
    // One writer per site at a time, so revision numbers never collide.
    lock(conn, tenant).await?;
    let rows: Vec<ThemeRow> = sqlx::query_as(
        "SELECT tenant_id, key, value FROM site_config \
         WHERE tenant_id = $1 AND (key = $2 OR starts_with(key, $3))",
    )
    .bind(tenant)
    .bind(DEFAULT_THEME_KEY)
    .bind(SETTINGS_PREFIX)
    .fetch_all(&mut *conn)
    .await?;
    let look = Look::of_rows(&rows).remove(&tenant).unwrap_or_default();
    // Numbered past the newest revision kept, not the live one, so a pointer
    // moved back to an earlier revision never collides with a later one.
    let (next, live): (i64, Option<sqlx::types::Json<BTreeMap<String, String>>>) = sqlx::query_as(
        "SELECT (SELECT COALESCE(MAX(revision), 0) + 1 FROM site_theme_revision \
                     WHERE tenant_id = $1), \
                    (SELECT files FROM site_theme_revision JOIN site_theme_live \
                     USING (tenant_id, revision) WHERE tenant_id = $1)",
    )
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await?;
    let note = match (note, &live) {
        (Some(note), _) => note,
        (None, Some(files)) if Look::of_files(files).as_ref() == Some(&look) => {
            return Ok(());
        }
        (None, None) if look == Look::default() => return Ok(()),
        (None, Some(_)) => IMPORTED,
        (None, None) => CREATED_FROM_EXISTING,
    };
    let files = look.files()?;
    let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(
        &files,
    )?));
    sqlx::query(
        "INSERT INTO site_theme_revision (id, tenant_id, revision, note, base_theme, files, sha256) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(next)
    .bind(note)
    .bind(&look.base)
    .bind(sqlx::types::Json(&files))
    .bind(&sha256)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO site_theme_live (tenant_id, revision) VALUES ($1, $2) \
         ON CONFLICT (tenant_id) DO UPDATE SET revision = EXCLUDED.revision",
    )
    .bind(tenant)
    .bind(next)
    .execute(&mut *conn)
    .await?;
    // Retention: the newest revisions within both limits, the live one (the
    // newest) always among them.
    sqlx::query(
        "DELETE FROM site_theme_revision WHERE tenant_id = $1 AND revision < $2 AND revision IN ( \
         SELECT revision FROM (SELECT revision, row_number() OVER newest AS n, \
             sum(octet_length(files::text)) OVER newest AS bytes FROM site_theme_revision \
             WHERE tenant_id = $1 WINDOW newest AS (ORDER BY revision DESC)) r \
         WHERE n > $3 OR bytes > $4)",
    )
    .bind(tenant)
    .bind(next)
    .bind(KEEP_REVISIONS)
    .bind(KEEP_BYTES)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn import(pool: &sqlx::PgPool, tenant: Uuid) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    record(&mut tx, tenant, None).await?;
    tx.commit().await?;
    Ok(())
}

/// `rows` ([`super::choice::read_rows`]) with each site's look taken from
/// its live revision, after recording as a revision every site whose rows
/// differ from it. A site whose rows could not be recorded keeps its rows,
/// so it renders what is stored.
pub(crate) async fn live_rows(
    pool: &sqlx::PgPool,
    mut rows: Vec<ThemeRow>,
) -> anyhow::Result<Vec<ThemeRow>> {
    let stored = Look::of_rows(&rows);
    let mut live = live_looks(pool).await?;
    let mut failed = HashSet::new();
    let mut recorded = false;
    let tenants: HashSet<Uuid> = stored.keys().chain(live.keys()).copied().collect();
    for tenant in tenants {
        let look = stored.get(&tenant).cloned().unwrap_or_default();
        let current = match live.get(&tenant) {
            Some(revision) => revision.as_ref() == Some(&look),
            None => look == Look::default(),
        };
        if current {
            continue;
        }
        match import(pool, tenant).await {
            Ok(()) => recorded = true,
            Err(e) => {
                tracing::warn!(tenant = %tenant, error = %e, "failed to record a site's theme settings as a revision");
                failed.insert(tenant);
            }
        }
    }
    if recorded {
        live = live_looks(pool).await?;
    }
    let looks: HashMap<Uuid, Look> = live
        .into_iter()
        .filter(|(tenant, _)| !failed.contains(tenant))
        .filter_map(|(tenant, look)| Some((tenant, look?)))
        .collect();
    rows.retain(|row| !(looks.contains_key(&row.tenant_id) && is_look_key(&row.key)));
    rows.extend(looks.iter().flat_map(|(tenant, look)| look.rows(*tenant)));
    Ok(rows)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(tenant: Uuid, key: &str, value: Value) -> ThemeRow {
        ThemeRow {
            tenant_id: tenant,
            key: key.to_string(),
            value,
        }
    }

    /// A look written as `theme.toml` reads back as the same rows the map
    /// was built from, for a chosen theme, kept settings and none chosen.
    #[test]
    fn a_look_reads_back_from_theme_toml_as_the_rows_it_came_from() {
        let tenant = Uuid::now_v7();
        let settings = |values: Value| json!({ "v": SETTINGS_VERSION, "values": values });
        let cases = [
            vec![
                row(tenant, DEFAULT_THEME_KEY, json!("bolina")),
                row(
                    tenant,
                    "theme_settings.bolina",
                    settings(json!({ "palette": "tramonto", "density": "airy", "mystery": 1.5 })),
                ),
                row(
                    tenant,
                    "theme_settings.foglio",
                    settings(json!({ "custom_palette": {
                        "page": "#fff8e7", "text": "#2b2118", "accent": "#b5451b" } })),
                ),
            ],
            vec![row(tenant, DEFAULT_THEME_KEY, json!("bolina"))],
            vec![row(
                tenant,
                "theme_settings.rivista",
                settings(json!({ "post_list": "grid" })),
            )],
        ];
        for rows in cases {
            let look = Look::of_rows(&rows).remove(&tenant).unwrap();
            let back = Look::of_files(&look.files().unwrap()).unwrap();
            let mut want: Vec<_> = rows
                .iter()
                .map(|r| (r.key.clone(), r.value.clone()))
                .collect();
            let mut got: Vec<_> = back
                .rows(tenant)
                .into_iter()
                .map(|r| (r.key, r.value))
                .collect();
            want.sort_by(|a, b| a.0.cmp(&b.0));
            got.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(got, want);
        }
    }

    /// A setting holding a null or a number TOML cannot hold, at any depth,
    /// reads as the theme's default and a value with no `values` object as
    /// all of them, so none is part of the look, and the look can always be
    /// saved.
    #[test]
    fn what_toml_cannot_hold_is_not_part_of_the_look() {
        let tenant = Uuid::now_v7();
        let rows = [
            row(tenant, DEFAULT_THEME_KEY, json!("bolina")),
            row(
                tenant,
                "theme_settings.bolina",
                json!({ "v": 1, "values": {
                    "palette": null, "density": "airy", "lines": u64::MAX,
                    "custom_palette": { "page": "#fff8e7", "text": "#2b2118",
                        "accent": "#b5451b", "extra": null } } }),
            ),
            row(tenant, "theme_settings.foglio", json!("not settings")),
        ];
        let look = Look::of_rows(&rows).remove(&tenant).unwrap();
        assert_eq!(
            look.defaults,
            json!({ "density": "airy" }).as_object().cloned()
        );
        assert!(look.kept.is_empty());
        assert!(look.files().is_ok());
    }
}
