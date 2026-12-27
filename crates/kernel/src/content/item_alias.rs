//! An item's web address, written as a value of the revision a save makes
//! (BG15x).
//!
//! The address is the item's `url_alias` row in its own language on the
//! stage the save is made on, and the revision records it
//! (`item_revision.alias`: the empty string for none, NULL only on revisions
//! saved before it was recorded). [`write()`] runs in the save's own
//! transaction, after the item row is written and before its revision is
//! inserted, beside [`crate::content::item_write::apply_row_effects`]:
//! revisions are immutable, so the value they record is known before the
//! insert. A save that leaves the address as it is writes nothing here, and
//! its revision records the value through `item_alias_value()` in the
//! insert itself.
//!
//! - A save of the item row (Live, or the stage a new item was made in)
//!   replaces the item's row on that stage.
//! - A save in a stage of an item that is not the stage's own writes the
//!   stage's row only, never Live's. An address unlike Live's is the stage's
//!   row plus a deletion record of Live's row in the stage, which hides
//!   Live's there ([`crate::models::UrlAlias::resolve_path`]) and which the
//!   publish carries out, the discard drops and the undo of the publish puts
//!   back, as it does any other deletion record. An address removed in the
//!   stage is the deletion record alone.
//!
//! Every write of a row of an item claims its address in `item_unique` (the
//! `url_alias_claim` trigger), so no two items hold one address on Live or
//! in any open stage. A refusal ([`taken`]) is the field error `unique` on
//! `url_alias`, and the caller's transaction rolls back.

use anyhow::{Context, Result};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::content::field_values::{FieldValueError, InvalidFieldValues};
use crate::content::unique::UNIQUE;

/// The form and API field an item's address is given in.
pub const FIELD: &str = "url_alias";

/// What a save does with the item's address.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AliasWrite {
    /// Leave it as it is on the stage the save is made on.
    #[default]
    Keep,
    /// Make it this path (stored with its leading slash).
    Set(String),
    /// Remove it: the item has no address there.
    Clear,
    /// A new item's automatic address (pathauto): this path, or the first
    /// free one of `{path}-1`, `{path}-2`, ... Never refused.
    Auto(String),
}

impl AliasWrite {
    /// What a form or an API request asked for: `None` (not posted) keeps
    /// the address, an empty value removes it, anything else sets it.
    pub fn requested(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            None => Self::Keep,
            Some("") => Self::Clear,
            Some(path) => Self::Set(crate::services::url_alias::normalize_path(path)),
        }
    }
}

/// The address `message` names, for a refusal.
fn refused(alias: &str) -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::coded(
        FIELD,
        UNIQUE,
        format!("The URL alias {alias} is already in use."),
    )])
    .into()
}

/// Whether `error` is an address another item (or a config page) holds:
/// the claim trigger's refusal or the unique index of `url_alias`.
pub fn taken(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .is_some_and(|db| {
                db.code().as_deref() == Some("23505")
                    && matches!(
                        db.constraint(),
                        Some("url_alias_claimed" | "uq_url_alias_tenant_alias_lang_stage")
                    )
            })
    })
}

/// `error`, or the `unique` refusal of `url_alias` naming `alias` when that
/// is what it is.
fn or_refused(error: anyhow::Error, alias: &str) -> anyhow::Error {
    if taken(&error) { refused(alias) } else { error }
}

/// The item a write is for, as its locked row has it.
#[derive(Debug, Clone, Copy)]
pub struct Holder<'a> {
    /// The item.
    pub id: Uuid,
    /// Its language: the language of the address its revision records.
    pub language: &'a str,
    /// The stage its row is on.
    pub row_stage: Uuid,
    /// The stage a pending revision is saved in, when the save is one.
    pub pending: Option<Uuid>,
    /// The revision the save makes.
    pub revision: Uuid,
    /// Who saves, for a deletion record.
    pub by: Option<Uuid>,
}

/// Write `requested` for `holder` in the save's transaction. Returns what
/// the revision records, or `None` when the save keeps the address and the
/// revision insert reads it (`item_alias_value()`).
///
/// # Errors
///
/// [`InvalidFieldValues`] with the `unique` refusal of `url_alias` when
/// another item holds the address on Live or in an open stage, or a config
/// page holds it on the stage written; or a statement's failure. The
/// caller rolls back.
pub async fn write(
    conn: &mut PgConnection,
    holder: Holder<'_>,
    requested: &AliasWrite,
) -> Result<Option<String>> {
    match (requested, holder.pending) {
        (AliasWrite::Keep, _) => Ok(None),
        (AliasWrite::Set(alias), None) => set_row(conn, holder, alias).await.map(Some),
        (AliasWrite::Clear, None) => {
            clear_on(conn, holder, holder.row_stage).await?;
            Ok(Some(String::new()))
        }
        (AliasWrite::Auto(base), None) => auto(conn, holder, base).await.map(Some),
        (AliasWrite::Set(alias) | AliasWrite::Auto(alias), Some(stage)) => {
            set_pending(conn, holder, stage, alias).await.map(Some)
        }
        (AliasWrite::Clear, Some(stage)) => {
            clear_on(conn, holder, stage).await?;
            if let Some((live, _)) = row_on(conn, holder, holder.row_stage).await? {
                record_deletion(conn, holder, stage, live).await?;
            }
            Ok(Some(String::new()))
        }
    }
}

/// The item's newest row on `stage` in its language: `(id, alias)`. On a
/// stage other than the item's own, only a row a revision wrote there
/// (`revision_id` set) is the item's address; another is an extra address
/// of the stage, left alone.
async fn row_on(
    conn: &mut PgConnection,
    holder: Holder<'_>,
    stage: Uuid,
) -> Result<Option<(Uuid, String)>> {
    sqlx::query_as(
        "SELECT id, alias FROM url_alias \
         WHERE item_id = $1 AND language = $2 AND stage_id = $3 \
         AND (stage_id = $4 OR revision_id IS NOT NULL) \
         ORDER BY created DESC, id DESC LIMIT 1",
    )
    .bind(holder.id)
    .bind(holder.language)
    .bind(stage)
    .bind(holder.row_stage)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the item's address")
}

/// Whether a stored address is the one asked for (`asked` is normalized,
/// `stored` may predate that): a form sent back as it was shown changes
/// nothing, even an address stored in a form it would not be written in now.
fn same(stored: &str, asked: &str) -> bool {
    stored == asked || crate::services::url_alias::normalize_path(stored) == asked
}

/// Give the item `alias` on `stage`: its newest row there changed in
/// place (another of its rows there at `alias` goes first), or a new row.
/// Returns the address the row holds: the stored one when it is `alias`
/// already.
async fn put_on(
    conn: &mut PgConnection,
    holder: Holder<'_>,
    stage: Uuid,
    alias: &str,
) -> Result<String> {
    let now = chrono::Utc::now().timestamp();
    let current = row_on(conn, holder, stage).await?;
    if let Some((_, stored)) = current.as_ref().filter(|(_, a)| same(a, alias)) {
        return Ok(stored.clone());
    }
    // An extra address of the item that is the one asked for becomes it.
    sqlx::query(
        "DELETE FROM url_alias WHERE item_id = $1 AND language = $2 AND stage_id = $3 \
         AND alias = $4",
    )
    .bind(holder.id)
    .bind(holder.language)
    .bind(stage)
    .bind(alias)
    .execute(&mut *conn)
    .await
    .context("failed to fold the item's extra address")?;
    let written = match current {
        Some((id, _)) => {
            sqlx::query(
                "UPDATE url_alias SET alias = $2, revision_id = $3, changed = $4 WHERE id = $1",
            )
            .bind(id)
            .bind(alias)
            .bind(holder.revision)
            .bind(now)
            .execute(&mut *conn)
            .await
        }
        None => {
            sqlx::query(
                "INSERT INTO url_alias \
                     (id, source, alias, language, stage_id, created, changed, tenant_id, revision_id) \
                 SELECT $1, '/item/' || i.id::text, $2, $3, $4, $5, $5, i.tenant_id, $6 \
                 FROM item i WHERE i.id = $7",
            )
            .bind(Uuid::now_v7())
            .bind(alias)
            .bind(holder.language)
            .bind(stage)
            .bind(now)
            .bind(holder.revision)
            .bind(holder.id)
            .execute(&mut *conn)
            .await
        }
    };
    written
        .map_err(anyhow::Error::from)
        .map_err(|e| or_refused(e, alias))?;
    Ok(alias.to_string())
}

/// A save of the item row at `alias`.
async fn set_row(conn: &mut PgConnection, holder: Holder<'_>, alias: &str) -> Result<String> {
    put_on(conn, holder, holder.row_stage, alias).await
}

/// A save in `stage` at `alias`: the stage's row, and Live's hidden in the
/// stage, unless `alias` is Live's own, which leaves the stage nothing of
/// its own.
async fn set_pending(
    conn: &mut PgConnection,
    holder: Holder<'_>,
    stage: Uuid,
    alias: &str,
) -> Result<String> {
    let live = row_on(conn, holder, holder.row_stage).await?;
    match live {
        Some((id, live_alias)) if same(&live_alias, alias) => {
            clear_on(conn, holder, stage).await?;
            drop_deletion(conn, stage, id).await?;
            Ok(live_alias)
        }
        live => {
            let written = put_on(conn, holder, stage, alias).await?;
            if let Some((id, _)) = live {
                record_deletion(conn, holder, stage, id).await?;
            }
            Ok(written)
        }
    }
}

/// Remove the item's rows on `stage` in its language: on another stage than
/// its own, only those a revision wrote there ([`row_on`]).
async fn clear_on(conn: &mut PgConnection, holder: Holder<'_>, stage: Uuid) -> Result<()> {
    sqlx::query(
        "DELETE FROM url_alias WHERE item_id = $1 AND language = $2 AND stage_id = $3 \
         AND (stage_id = $4 OR revision_id IS NOT NULL)",
    )
    .bind(holder.id)
    .bind(holder.language)
    .bind(stage)
    .bind(holder.row_stage)
    .execute(&mut *conn)
    .await
    .context("failed to remove the item's address")?;
    Ok(())
}

/// Record in `stage` that Live's row `row` goes at publish, based on its
/// version now (a Live change to it meanwhile is the publish's conflict).
async fn record_deletion(
    conn: &mut PgConnection,
    holder: Holder<'_>,
    stage: Uuid,
    row: Uuid,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO stage_deletion \
             (stage_id, entity_type, entity_id, deleted_at, deleted_by, base_version) \
         SELECT $1, 'url_alias', t.id::text, $3, $4, \
                md5((to_jsonb(t) - 'stage_id' - 'changed' - 'created' - 'item_id' \
                     - 'revision_id')::text) \
         FROM url_alias t WHERE t.id = $2 \
         ON CONFLICT (stage_id, entity_type, entity_id) DO NOTHING",
    )
    .bind(stage)
    .bind(row)
    .bind(chrono::Utc::now().timestamp())
    .bind(holder.by)
    .execute(&mut *conn)
    .await
    .context("failed to record the address's removal in the stage")?;
    Ok(())
}

/// Drop `stage`'s record that Live's row `row` goes.
async fn drop_deletion(conn: &mut PgConnection, stage: Uuid, row: Uuid) -> Result<()> {
    sqlx::query(
        "DELETE FROM stage_deletion WHERE stage_id = $1 AND entity_type = 'url_alias' \
         AND entity_id = $2",
    )
    .bind(stage)
    .bind(row.to_string())
    .execute(&mut *conn)
    .await
    .context("failed to drop the stage's removal of the address")?;
    Ok(())
}

/// How many suffixed forms of an automatic address are tried before one
/// with a random tail.
const AUTO_SUFFIXES: usize = 100;

/// A new item's automatic address: `base`, or the first suffixed form no
/// row of any stage holds and no item claims, each tried in a savepoint so
/// a concurrent claim of it moves on to the next.
async fn auto(conn: &mut PgConnection, holder: Holder<'_>, base: &str) -> Result<String> {
    let mut candidates: Vec<String> = Vec::with_capacity(AUTO_SUFFIXES + 1);
    candidates.push(base.to_string());
    candidates.extend((1..AUTO_SUFFIXES).map(|n| format!("{base}-{n}")));
    candidates.push(format!(
        "{base}-{}",
        &Uuid::now_v7().simple().to_string()[24..]
    ));
    let held: Vec<String> = sqlx::query_scalar(
        "SELECT a.alias FROM url_alias a JOIN item i ON i.id = $2 \
         WHERE a.alias = ANY($1) AND a.tenant_id = i.tenant_id \
         UNION SELECT substring(u.value_key FROM 3) FROM item_unique u JOIN item i ON i.id = $2 \
         WHERE u.tenant_id = i.tenant_id AND u.item_type = '*' \
           AND u.value_key = ANY(SELECT 'v:' || c FROM unnest($1::text[]) AS c)",
    )
    .bind(&candidates)
    .bind(holder.id)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the addresses taken")?;
    for candidate in candidates.iter().filter(|c| !held.contains(c)) {
        sqlx::query("SAVEPOINT item_alias_auto")
            .execute(&mut *conn)
            .await
            .context("failed to start the automatic address's savepoint")?;
        match put_on(conn, holder, holder.row_stage, candidate).await {
            Ok(_) => {
                sqlx::query("RELEASE SAVEPOINT item_alias_auto")
                    .execute(&mut *conn)
                    .await
                    .context("failed to keep the automatic address")?;
                return Ok(candidate.clone());
            }
            Err(e) if e.is::<InvalidFieldValues>() => {
                sqlx::query("ROLLBACK TO SAVEPOINT item_alias_auto")
                    .execute(&mut *conn)
                    .await
                    .context("failed to drop a taken automatic address")?;
            }
            Err(e) => return Err(e),
        }
    }
    anyhow::bail!("no automatic address from {base} is free")
}

/// The address item `id` has on `stage` (its own row's stage when `None`):
/// what its edit form shows there, the empty string for none.
pub async fn value_on(pool: &sqlx::PgPool, id: Uuid, stage: Option<Uuid>) -> Result<String> {
    let value: Option<String> = sqlx::query_scalar("SELECT item_alias_value($1, $2)")
        .bind(id)
        .bind(stage)
        .fetch_one(pool)
        .await
        .context("failed to read the item's address")?;
    Ok(value.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reads_as_keep_clear_or_set() {
        assert_eq!(AliasWrite::requested(None), AliasWrite::Keep);
        assert_eq!(AliasWrite::requested(Some("  ")), AliasWrite::Clear);
        assert_eq!(
            AliasWrite::requested(Some("about")),
            AliasWrite::Set("/about".to_string())
        );
    }
}
