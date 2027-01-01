//! Comments, with the ids and dates the file gives.
//!
//! A comment is an item ([`crate::content::comment_kind`]): its values are
//! checked by the rules of the comment type, as every way to write one checks
//! them, and its place in the thread, its item's counts and its revision are
//! written there. The text format: any the site has (with `--as`, one that
//! user may use). Whether the item's type takes new comments is not asked: that
//! setting decides what visitors may post, and a closed thread keeps the
//! comments it already has.

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use super::record::CommentRecord;
use super::{Outcome, Run, SiteTable, refuse_other_site, require_id, require_order, require_user};
use crate::content::comment_fields;
use crate::content::comment_kind::{self, ImportedComment, NewComment};
use crate::content::item_write::{ItemRow, WriteStage, apply_row_effects};
use crate::content::media::adopt_files;
use crate::models::CommentStatus;
use crate::models::comment::normalize_subject;

/// A stored comment, as a record would describe it.
#[derive(Debug, PartialEq)]
struct StoredComment {
    item_id: Uuid,
    parent_id: Option<Uuid>,
    author_id: Uuid,
    subject: Option<String>,
    body: String,
    body_format: String,
    status: i16,
    created: i64,
    changed: i64,
}

/// The stored comment `id` of the run's site with its title and fields.
#[derive(sqlx::FromRow)]
struct StoredRow {
    host_id: Uuid,
    item_type: String,
    author_id: Uuid,
    title: String,
    fields: Value,
    status: i16,
    created: i64,
    changed: i64,
}

impl StoredRow {
    /// Read it, locked for the rest of the import when `lock`; the caller then
    /// holds its thread ([`comment_kind::hold_thread`]), which every write takes
    /// first.
    async fn find(run: &mut Run<'_>, id: Uuid, lock: bool) -> Result<Option<Self>> {
        sqlx::query_as(if lock {
            "SELECT host_id, type AS item_type, author_id, title, fields, status, created, changed FROM item \
             WHERE id = $1 AND tenant_id = $2 AND kind = 1 AND host_id IS NOT NULL FOR UPDATE"
        } else {
            "SELECT host_id, type AS item_type, author_id, title, fields, status, created, changed FROM item \
             WHERE id = $1 AND tenant_id = $2 AND kind = 1 AND host_id IS NOT NULL"
        })
        .bind(id)
        .bind(run.tenant)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up the comment")
    }

    fn as_record(&self) -> StoredComment {
        let body = &self.fields["body"];
        let text = |key: &str| body[key].as_str().unwrap_or_default().to_string();
        StoredComment {
            item_id: self.host_id,
            parent_id: self.fields["parent"].as_str().and_then(|p| p.parse().ok()),
            author_id: self.author_id,
            subject: normalize_subject(Some(&self.title)),
            body: text("value"),
            body_format: text("format"),
            status: self.status,
            created: self.created,
            changed: self.changed,
        }
    }
}

/// Import one `comment` record.
pub(crate) async fn import_comment(run: &mut Run<'_>, r: CommentRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    require_order(r.created, r.changed)?;
    let subject = normalize_subject(r.subject.as_deref());
    let body_format = r
        .body_format
        .clone()
        .unwrap_or_else(|| "filtered_html".to_string());
    super::require_format(run, &body_format)?;
    let status = r.status.unwrap_or(CommentStatus::Published.as_i16());
    if CommentStatus::from_i16(status).is_none() {
        anyhow::bail!("status must be 0, 1, 2 or 3, not {status}");
    }

    let wanted = StoredComment {
        item_id: r.item_id,
        parent_id: r.parent_id,
        author_id: r.author_id,
        subject,
        body: r.body.clone(),
        body_format,
        status,
        created: r.created,
        changed: r.changed,
    };
    let mut row = StoredRow::find(run, r.id, false).await?;
    if let Some(found) = &row
        && (found.as_record() != wanted || r.fields.is_some())
    {
        comment_kind::hold_thread(&mut run.tx, found.host_id).await?;
        row = StoredRow::find(run, r.id, true).await?;
    }
    let stored = row.as_ref().map(StoredRow::as_record);
    // What the file says of the fields the comment type adds: a field it does
    // not name stays as it is, and a null takes a value away.
    for value in r.fields.iter().flat_map(|f| f.values()) {
        if let Some(format) = value["format"].as_str() {
            super::require_format(run, format)?;
        }
    }
    let extra_unchanged = |row: &StoredRow| {
        r.fields
            .iter()
            .flatten()
            .all(|(name, value)| row.fields.get(name).unwrap_or(&Value::Null) == value)
    };
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Comment, r.id).await?;
        let taken: Option<i32> = sqlx::query_scalar("SELECT 1 FROM item WHERE id = $1")
            .bind(r.id)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the comment's id")?;
        if taken.is_some() {
            anyhow::bail!(
                "{} is the id of an item; a comment needs an id of its own",
                r.id
            );
        }
    }
    if let Some(stored) = &stored {
        if *stored == wanted && row.as_ref().is_some_and(extra_unchanged) {
            return Ok(Outcome::Unchanged);
        }
        // Its place in the thread is given once, when it is written.
        if stored.item_id != wanted.item_id || stored.parent_id != wanted.parent_id {
            anyhow::bail!(
                "comment {} is stored on another item or under another parent; \
                 a comment is not moved",
                r.id
            );
        }
    }

    let host_type: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT type FROM item WHERE id = $1 AND tenant_id = $2 AND {}",
        crate::content::kind::standalone_predicate(),
    )))
    .bind(r.item_id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the item")?;
    let Some(host_type) = host_type else {
        refuse_other_site(run, SiteTable::Item, r.item_id).await?;
        anyhow::bail!(
            "item {} does not exist (stored, or on an earlier line)",
            r.item_id
        );
    };
    // A stored comment stays of its type; a new one is of the type its item's
    // names now.
    let item_type = match &row {
        Some(row) => row.item_type.clone(),
        None => comment_type_of(run, host_type).await?,
    };
    if let Some(parent) = r.parent_id {
        let on: Option<Uuid> = sqlx::query_scalar(
            "SELECT host_id FROM item WHERE id = $1 AND tenant_id = $2 AND kind = 1",
        )
        .bind(parent)
        .bind(run.tenant)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up the parent comment")?;
        match on {
            None => anyhow::bail!(
                "parent comment {parent} does not exist (stored, or on an earlier line)"
            ),
            Some(item) if item != r.item_id => {
                anyhow::bail!("parent comment {parent} is on another item")
            }
            Some(_) => {}
        }
    }
    // An anonymous visitor's comment records the anonymous author marker, as
    // the comment form does; every other author is an account of this site.
    if !r.author_id.is_nil() {
        require_user(run, r.author_id, "author_id").await?;
    }

    let new = NewComment {
        host_id: wanted.item_id,
        parent_id: wanted.parent_id,
        subject: wanted.subject,
        body: Some(wanted.body),
        body_format: Some(wanted.body_format),
    };
    let (title, fields, refs): (String, Value, _) = run
        .state
        .items()
        .check_imported_comment(
            &new,
            &item_type,
            r.fields,
            row.as_ref().map(|s| (s.title.as_str(), &s.fields)),
        )
        .await?;
    let comment = ImportedComment {
        id: r.id,
        host_id: r.item_id,
        item_type: &item_type,
        parent_id: r.parent_id,
        author_id: r.author_id,
        title: &title,
        fields: &fields,
        status,
        created: r.created,
        changed: r.changed,
    };
    let late = match &row {
        None => comment_kind::place_import(&mut run.tx, &comment).await?,
        Some(row) => {
            comment_kind::change_import(&mut run.tx, &comment).await?;
            row.created != r.created
        }
    };
    if late {
        run.threads_to_order.insert(r.item_id);
    }
    let item = |fields| ItemRow {
        id: r.id,
        item_type: &item_type,
        fields,
        menu: None,
    };
    adopt_files(
        &mut run.tx,
        item(&fields),
        &refs.ids,
        &refs.named,
        Some(run.state.files().storage().as_ref()),
        None,
    )
    .await?;
    apply_row_effects(
        &mut run.tx,
        row.as_ref().map(|s| item(&s.fields)),
        Some(item(&fields)),
        WriteStage::Row,
    )
    .await?;
    Ok(if row.is_none() {
        Outcome::Created
    } else {
        Outcome::Updated
    })
}

/// The type of the comments on items of `host_type`, read once for each type.
async fn comment_type_of(run: &mut Run<'_>, host_type: String) -> Result<String> {
    if let Some(known) = run.comment_types.get(&host_type) {
        return Ok(known.clone());
    }
    let row = crate::models::ItemType::find_by_type(&mut *run.tx, &host_type).await?;
    let named = comment_fields::type_of(row.as_ref().map(|t| &t.settings)).to_string();
    run.comment_types.insert(host_type, named.clone());
    Ok(named)
}

/// Import one `delete` record naming a comment: remove it, through
/// [`comment_kind::remove_in`], the same path `CommentService::delete` (the
/// admin delete link) takes. Its replies go with it, and the search entry and
/// the item's comment count follow. An id that is not a stored comment is
/// unchanged, so a rerun is idempotent.
pub(crate) async fn delete_comment(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    let Some(stored) = StoredRow::find(run, id, false).await? else {
        refuse_other_site(run, SiteTable::Comment, id).await?;
        return Ok(Outcome::Unchanged);
    };
    comment_kind::remove_in(&mut run.tx, stored.host_id, id).await?;
    Ok(Outcome::Deleted)
}
