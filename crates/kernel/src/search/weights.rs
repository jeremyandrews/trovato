//! A site's own search weights (hosted tenancy part S11,
//! `docs/design/hosted-tenancy.md`, "What S11 built").
//!
//! `search_field_config` holds the weights the kernel and the plugins ship, and
//! `site_search_field_config` those a site set, the main site included. What a
//! site owns is the whole set of one type: until it changes one it reads the
//! shipped set, and its first change copies that set, so that the others stay as
//! they were and a weight taken away stays away. An own set also has a row that
//! names no field, so that it may be empty and can be locked.
//!
//! Which set a site reads is decided in one place, the SQL function
//! `search_weights_of(site, type)`, which the search vector, the screens, the
//! configuration and the static index all read.

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use super::FieldConfig;
use crate::config_storage::SearchFieldConfig;
use crate::models::tenant::DEFAULT_TENANT_ID;

/// What the config file of a shipped weight a site took away has as its
/// weight.
pub const REMOVED: &str = "none";

/// The weights `site` reads for `item_type`, by field.
///
/// # Errors
///
/// When the statement fails.
pub async fn list(pool: &PgPool, site: Uuid, item_type: &str) -> Result<Vec<FieldConfig>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT field_name, weight FROM search_weights_of($1, $2) ORDER BY field_name",
    )
    .bind(site)
    .bind(item_type)
    .fetch_all(pool)
    .await
    .context("failed to list the search weights")?;
    Ok(rows
        .into_iter()
        .map(|(field_name, weight)| FieldConfig {
            field_name,
            weight: weight.chars().next().unwrap_or('D'),
        })
        .collect())
}

/// What an audit row calls the search weights of a content type, which is the
/// row's entity id.
pub const AUDIT_ENTITY: &str = "search_weights";

/// The weights the kernel and the plugins ship for `item_type`, by field: those
/// of a site that set none.
///
/// # Errors
///
/// When the statement fails.
pub async fn shipped(pool: &PgPool, item_type: &str) -> Result<Vec<FieldConfig>> {
    // The nil id is no site's, so none of it has a set of its own.
    list(pool, Uuid::nil(), item_type).await
}

/// Whether `site` has a set of its own for `item_type`, which may be empty.
///
/// # Errors
///
/// When the statement fails.
pub async fn is_own(pool: &PgPool, site: Uuid, item_type: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM site_search_field_config \
                        WHERE tenant_id = $1 AND item_type = $2)",
    )
    .bind(site)
    .bind(item_type)
    .fetch_one(pool)
    .await
    .context("failed to look for the site's own search weights")
}

/// Make the weights of `item_type` the site's own to change, on `conn`: the
/// shipped ones when it had none, and locked, so that two changes take turns.
/// Whether it had none.
async fn open_in(conn: &mut sqlx::PgConnection, site: Uuid, item_type: &str) -> Result<bool> {
    crate::models::ItemType::wait_for_site_deletions(conn).await?;
    // `xmax` is 0 on a row this statement inserted.
    let opened: bool = sqlx::query_scalar(
        "INSERT INTO site_search_field_config (tenant_id, item_type, field_name) \
         VALUES ($1, $2, '') \
         ON CONFLICT (tenant_id, item_type, field_name) DO UPDATE SET weight = NULL \
         RETURNING xmax = 0",
    )
    .bind(site)
    .bind(item_type)
    .fetch_one(&mut *conn)
    .await
    .context("failed to open the site's search weights")?;
    if opened {
        sqlx::query(
            "INSERT INTO site_search_field_config (tenant_id, item_type, field_name, id, weight) \
             SELECT $1, $2, c.field_name, c.id, c.weight FROM search_field_config c \
             WHERE c.bundle = $2 AND NOT c.superseded",
        )
        .bind(site)
        .bind(item_type)
        .execute(&mut *conn)
        .await
        .context("failed to copy the shipped search weights to the site")?;
    }
    Ok(opened)
}

/// Queue what follows from a change of the weights `site` reads for
/// `item_type`, in the change's own transaction: the static index's pages of
/// that site's items of the type, and their search vectors.
///
/// # Errors
///
/// When a statement fails.
pub(crate) async fn changed_in(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    item_type: &str,
) -> Result<()> {
    // A weight is in every page of the type, as data-pagefind-weight.
    super::index_queue::enqueue_type(&mut *conn, Some(site), item_type, "field_config").await?;
    crate::services::catalogue_split::queue_vectors_in(conn, site, item_type).await
}

/// Give `field_name` of `item_type` the weight `weight` on `site`, which has its
/// own set of the type from here on, also when it read that weight already.
/// Whether that changed the site's set.
///
/// # Errors
///
/// When the site has no such type, or a statement fails.
pub async fn set(
    pool: &PgPool,
    site: Uuid,
    item_type: &str,
    field_name: &str,
    weight: char,
) -> Result<bool> {
    let mut tx = pool.begin().await.context("failed to begin")?;
    let opened = open_in(&mut tx, site, item_type).await?;
    let written = sqlx::query(
        "INSERT INTO site_search_field_config AS w (tenant_id, item_type, field_name, id, weight) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (tenant_id, item_type, field_name) DO UPDATE SET weight = EXCLUDED.weight \
         WHERE w.weight <> EXCLUDED.weight",
    )
    .bind(site)
    .bind(item_type)
    .bind(field_name)
    .bind(Uuid::now_v7())
    .bind(weight.to_string())
    .execute(&mut *tx)
    .await
    .context("failed to set the search weight")?;
    let reweighted = written.rows_affected() > 0;
    if reweighted {
        changed_in(&mut tx, site, item_type).await?;
    }
    if reweighted || opened {
        tx.commit().await.context("failed to commit")?;
    }
    Ok(reweighted || opened)
}

/// Take the weight of `field_name` of `item_type` away on `site`, a shipped one
/// too: whether there was one.
///
/// # Errors
///
/// When a statement fails.
pub async fn remove(pool: &PgPool, site: Uuid, item_type: &str, field_name: &str) -> Result<bool> {
    if !list(pool, site, item_type)
        .await?
        .iter()
        .any(|w| w.field_name == field_name)
    {
        return Ok(false);
    }
    let mut tx = pool.begin().await.context("failed to begin")?;
    open_in(&mut tx, site, item_type).await?;
    let removed = remove_in(&mut tx, site, item_type, field_name).await?;
    if removed {
        changed_in(&mut tx, site, item_type).await?;
        tx.commit().await.context("failed to commit")?;
    }
    Ok(removed)
}

/// [`remove`] from a set that is open.
async fn remove_in(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    item_type: &str,
    field_name: &str,
) -> Result<bool> {
    let removed = sqlx::query(
        "DELETE FROM site_search_field_config \
         WHERE tenant_id = $1 AND item_type = $2 AND field_name = $3 AND field_name <> ''",
    )
    .bind(site)
    .bind(item_type)
    .bind(field_name)
    .execute(&mut *conn)
    .await
    .context("failed to remove the search weight")?;
    Ok(removed.rows_affected() > 0)
}

/// Drop the set `site` has of its own for `item_type`, so that it reads the
/// shipped one again: whether it had one.
///
/// # Errors
///
/// When a statement fails.
pub async fn restore(pool: &PgPool, site: Uuid, item_type: &str) -> Result<bool> {
    let mut tx = pool.begin().await.context("failed to begin")?;
    crate::models::ItemType::wait_for_site_deletions(&mut tx).await?;
    let dropped = drop_in(&mut tx, site, item_type).await?;
    if dropped {
        changed_in(&mut tx, site, item_type).await?;
        tx.commit().await.context("failed to commit")?;
    }
    Ok(dropped)
}

async fn drop_in(conn: &mut sqlx::PgConnection, site: Uuid, item_type: &str) -> Result<bool> {
    let dropped =
        sqlx::query("DELETE FROM site_search_field_config WHERE tenant_id = $1 AND item_type = $2")
            .bind(site)
            .bind(item_type)
            .execute(&mut *conn)
            .await
            .context("failed to drop the site's own search weights")?;
    Ok(dropped.rows_affected() > 0)
}

/// Give each of `sites` the set the main site has of its own for its template
/// `item_type`, unless the site has one, on `conn`: whether any was given.
///
/// # Errors
///
/// When a statement fails.
pub(crate) async fn copy_from_main_in(
    conn: &mut sqlx::PgConnection,
    sites: &[Uuid],
    item_type: &str,
) -> Result<bool> {
    let given = sqlx::query(
        "INSERT INTO site_search_field_config (tenant_id, item_type, field_name, id, weight) \
         SELECT s.id, m.item_type, m.field_name, m.id, m.weight \
         FROM site_search_field_config m CROSS JOIN unnest($1::uuid[]) AS s(id) \
         WHERE m.tenant_id = $2 AND m.item_type = $3 AND s.id <> $2 \
           AND NOT EXISTS (SELECT 1 FROM site_search_field_config o \
                           WHERE o.tenant_id = s.id AND o.item_type = $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(sites)
    .bind(DEFAULT_TENANT_ID)
    .bind(item_type)
    .execute(&mut *conn)
    .await
    .context("failed to copy the template's search weights")?;
    Ok(given.rows_affected() > 0)
}

/// Make the weights of `site` for `item_type` those of the main site's template
/// of the name, on `conn`: whether they were others.
///
/// # Errors
///
/// When a statement fails.
pub(crate) async fn follow_main_in(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    item_type: &str,
) -> Result<bool> {
    let same: bool = sqlx::query_scalar(
        "WITH own AS (SELECT field_name, weight FROM site_search_field_config \
                      WHERE tenant_id = $1 AND item_type = $3), \
              main AS (SELECT field_name, weight FROM site_search_field_config \
                       WHERE tenant_id = $2 AND item_type = $3) \
         SELECT NOT EXISTS (SELECT * FROM own EXCEPT SELECT * FROM main) \
            AND NOT EXISTS (SELECT * FROM main EXCEPT SELECT * FROM own)",
    )
    .bind(site)
    .bind(DEFAULT_TENANT_ID)
    .bind(item_type)
    .fetch_one(&mut *conn)
    .await
    .context("failed to compare the search weights with the template's")?;
    if same {
        return Ok(false);
    }
    drop_in(conn, site, item_type).await?;
    copy_from_main_in(conn, &[site], item_type).await?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Every weight `site` reads, and each shipped one it took away as [`REMOVED`],
/// of the type `item_type` alone or of the id `id` alone when given: what the
/// configuration of the site holds.
///
/// # Errors
///
/// When the statement fails.
pub async fn configured(
    pool: &PgPool,
    site: Uuid,
    item_type: Option<&str>,
    id: Option<Uuid>,
) -> Result<Vec<SearchFieldConfig>> {
    sqlx::query_as::<_, SearchFieldConfig>(
        "SELECT s.id, s.item_type::text AS bundle, s.field_name::text, s.weight::text \
         FROM site_search_field_config s \
         WHERE s.tenant_id = $1 AND s.field_name <> '' \
           AND ($2::text IS NULL OR s.item_type = $2) AND ($3::uuid IS NULL OR s.id = $3) \
         UNION ALL \
         SELECT c.id, c.bundle::text, c.field_name::text, \
                CASE WHEN o.own THEN $4 ELSE c.weight::text END \
         FROM search_field_config c \
         CROSS JOIN LATERAL (SELECT EXISTS (SELECT 1 FROM site_search_field_config m \
                                            WHERE m.tenant_id = $1 AND m.item_type = c.bundle) \
                                    AS own) o \
         WHERE NOT c.superseded \
           AND NOT EXISTS (SELECT 1 FROM site_search_field_config f \
                           WHERE f.tenant_id = $1 AND f.item_type = c.bundle \
                             AND f.field_name = c.field_name) \
           AND ($2::text IS NULL OR c.bundle = $2) AND ($3::uuid IS NULL OR c.id = $3) \
         ORDER BY 2, 3",
    )
    .bind(site)
    .bind(item_type)
    .bind(id)
    .bind(REMOVED)
    .fetch_all(pool)
    .await
    .context("failed to list the site's search weights")
}

/// Write `config` as `site`'s: a weight, or that the site has none for the field
/// ([`REMOVED`]). Nothing is written when the site reads that already: whether
/// anything was.
///
/// # Errors
///
/// When the weight is none, the site has no such type, or a statement fails.
pub async fn configure(pool: &PgPool, site: Uuid, config: &SearchFieldConfig) -> Result<bool> {
    if let Some(problem) = problem(config) {
        anyhow::bail!("invalid search_field_config.{}: {problem}", config.id);
    }
    let removes = config.weight == REMOVED;
    let read = configured(pool, site, Some(&config.bundle), None).await?;
    let same = match read.iter().find(|r| r.field_name == config.field_name) {
        // A weight of the site's own takes the file's id, so that the file names
        // it from here on; a shipped one is no less shipped for a file.
        Some(read) => {
            read.weight == config.weight
                && (removes || read.id == config.id || !is_own(pool, site, &config.bundle).await?)
        }
        None => removes,
    };
    if same {
        return Ok(false);
    }
    let mut tx = pool.begin().await.context("failed to begin")?;
    open_in(&mut tx, site, &config.bundle).await?;
    // The weight the id named, of another field or type, moves here.
    let moved: Vec<String> = sqlx::query_scalar(
        "DELETE FROM site_search_field_config \
         WHERE tenant_id = $1 AND field_name <> '' \
           AND (id = $2 OR (item_type = $3 AND field_name = $4)) \
         RETURNING item_type::text",
    )
    .bind(site)
    .bind(config.id)
    .bind(&config.bundle)
    .bind(&config.field_name)
    .fetch_all(&mut *tx)
    .await
    .context("failed to replace the search weight")?;
    if !removes {
        sqlx::query(
            "INSERT INTO site_search_field_config (tenant_id, item_type, field_name, id, weight) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(site)
        .bind(&config.bundle)
        .bind(&config.field_name)
        .bind(config.id)
        .bind(&config.weight)
        .execute(&mut *tx)
        .await
        .context("failed to save the search weight")?;
    }
    let mut types: std::collections::BTreeSet<&str> = moved.iter().map(String::as_str).collect();
    types.insert(&config.bundle);
    for item_type in types {
        changed_in(&mut tx, site, item_type).await?;
    }
    tx.commit().await.context("failed to commit")?;
    Ok(true)
}

/// Why `config` names no weight a site could have.
pub fn problem(config: &SearchFieldConfig) -> Option<String> {
    if config.field_name.is_empty() {
        return Some("it names no field".to_string());
    }
    (!["A", "B", "C", "D", REMOVED].contains(&config.weight.as_str())).then(|| {
        format!(
            "its weight is '{}', which is none of A, B, C, D and {REMOVED}",
            config.weight
        )
    })
}

/// Take the weight with the id `id` away from `site`: the weight it was, if there
/// was one.
///
/// # Errors
///
/// When a statement fails.
pub async fn unconfigure(pool: &PgPool, site: Uuid, id: Uuid) -> Result<Option<SearchFieldConfig>> {
    let held = configured(pool, site, None, Some(id)).await?.pop();
    let Some(held) = held.filter(|held| held.weight != REMOVED) else {
        return Ok(None);
    };
    let removed = remove(pool, site, &held.bundle, &held.field_name).await?;
    Ok(removed.then_some(held))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_names_a_field_and_a_weight_or_none() {
        let config = |field: &str, weight: &str| SearchFieldConfig {
            id: Uuid::nil(),
            bundle: "page".to_string(),
            field_name: field.to_string(),
            weight: weight.to_string(),
        };
        for weight in ["A", "B", "C", "D", REMOVED] {
            assert_eq!(problem(&config("body", weight)), None, "{weight}");
        }
        assert!(problem(&config("body", "E")).is_some());
        assert!(problem(&config("body", "")).is_some());
        assert!(problem(&config("", "B")).is_some());
    }
}
