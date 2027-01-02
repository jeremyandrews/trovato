//! Where a media item is used, and its delete (BG15 part 9).
//!
//! A use is a row of `item_reference` naming the media item
//! ([`crate::content::references`]). Three questions are asked of them:
//!
//! - **May it be deleted?** Not while a published Live item uses it
//!   ([`PUBLISHED_USE_SQL`], one probe of the partial index
//!   `item_reference_published`) or an open stage revision does
//!   ([`STAGED_USE_SQL`], one probe of the primary key on its target), each a
//!   read of one row under a `LIMIT 1`. A holder of `administer media` may force it.
//!   A use by an unpublished Live item does not block: the confirmation names
//!   it. Neither statement carries a site filter: the media item was read on
//!   the request's site first, and every row naming it is of that site (a row
//!   never names an item of another site), so the filter would add nothing but
//!   a read of the table, which the index only scans exist to avoid.
//! - **Where is it used?** [`used_in`]: the rows by keyset on the primary key,
//!   a page at a time, each source checked by the item access rule, so a
//!   reader never sees a title they may not view.
//! - **How many uses?** The aggregate [`crate::aggregate::MEDIA_USES`], moved
//!   by every write of the rows; never a count of them.
//!
//! [`delete`] is the one delete the screens and the `media_delete` tool make:
//! the checks, `ItemService::delete`, then each of the media item's files and
//! their derivatives out of `FileStorage`, each purge queued at the edge.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde::Serialize;
use uuid::Uuid;

use crate::access::media::ADMINISTER_MEDIA;
use crate::models::Item;
use crate::models::stage::LIVE_STAGE_ID;
use crate::state::AppState;
use crate::tap::UserContext;

/// One row when a published Live item uses the media item `$1`, else none.
pub const PUBLISHED_USE_SQL: &str = "SELECT 1 FROM item_reference \
     WHERE target_id = $1 AND source_live_published LIMIT 1";

/// One row when an open stage revision, or an item made in a stage, uses the
/// media item `$1`, else none; `$2` is the Live stage's id.
pub const STAGED_USE_SQL: &str = "SELECT 1 FROM item_reference \
     WHERE target_id = $1 AND stage_id <> $2 LIMIT 1";

/// One row when an unpublished Live item uses the media item `$1`, else none;
/// `$2` is the Live stage's id.
const UNPUBLISHED_USE_SQL: &str = "SELECT 1 FROM item_reference \
     WHERE target_id = $1 AND stage_id = $2 AND NOT source_live_published LIMIT 1";

/// How many rows a page of "used in" reads.
pub const USED_IN_PER_PAGE: usize = 20;

/// How many users of a media item a refused delete names, at most.
pub const NAMED_USERS: usize = 10;

/// Above this many uses, an edit of a media item purges everything rather than
/// naming each item that uses it.
pub const PURGE_NAMED_MAX: i64 = 1_000;

/// The kinds of use a media item has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Uses {
    /// A published Live item uses it.
    pub published: bool,
    /// An open stage revision, or an item made in a stage, uses it.
    pub staged: bool,
    /// An unpublished Live item uses it.
    pub unpublished: bool,
}

impl Uses {
    /// Whether a delete is refused unless forced.
    pub fn blocks(&self) -> bool {
        self.published || self.staged
    }

    /// Whether anything uses it.
    pub fn any(&self) -> bool {
        self.published || self.staged || self.unpublished
    }
}

/// The kinds of use of the media item `media`: three probes, each a `LIMIT 1`.
///
/// # Errors
///
/// A statement's failure.
pub async fn uses(pool: &sqlx::PgPool, media: Uuid) -> Result<Uses> {
    let mut conn = pool.acquire().await?;
    uses_in(&mut conn, media).await
}

/// [`uses`] on the caller's connection, such as the delete's transaction once
/// it holds the media item's row.
///
/// # Errors
///
/// A statement's failure.
pub async fn uses_in(conn: &mut sqlx::PgConnection, media: Uuid) -> Result<Uses> {
    let published: Option<i32> = sqlx::query_scalar(PUBLISHED_USE_SQL)
        .bind(media)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to ask whether a published item uses a media item")?;
    let staged: Option<i32> = sqlx::query_scalar(STAGED_USE_SQL)
        .bind(media)
        .bind(LIVE_STAGE_ID)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to ask whether a stage uses a media item")?;
    let unpublished: Option<i32> = sqlx::query_scalar(UNPUBLISHED_USE_SQL)
        .bind(media)
        .bind(LIVE_STAGE_ID)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to ask whether an unpublished item uses a media item")?;
    Ok(Uses {
        published: published.is_some(),
        staged: staged.is_some(),
        unpublished: unpublished.is_some(),
    })
}

/// A row of `item_reference` past its target: its place in the primary key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseKey {
    /// The source of the row.
    pub source: Uuid,
    /// The field of the row.
    pub field: String,
    /// The stage of the row.
    pub stage: Uuid,
}

/// Where a page of "used in" starts: `skip` rows past `anchor`, by the
/// primary key of `item_reference` past its target, or past the first row
/// when there is no anchor. The anchor is always a row the reader was shown,
/// so the address never names an item the reader may not view; the rows
/// after it that were not shown are only counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UseCursor {
    /// The last row the reader was shown, if any.
    pub anchor: Option<UseKey>,
    /// How many rows after it the reader has already paged past.
    pub skip: usize,
}

/// The most rows a cursor may skip: a bound on what one page reads.
const MAX_SKIP: usize = 100_000;

impl UseCursor {
    /// The cursor `token` writes ([`Self::token`]), or `None`.
    pub fn parse(token: &str) -> Option<Self> {
        let mut parts = token.splitn(4, '.');
        let skip: usize = parts.next()?.parse().ok()?;
        if skip > MAX_SKIP {
            return None;
        }
        let Some(source) = parts.next() else {
            return Some(Self { anchor: None, skip });
        };
        let source = source.parse().ok()?;
        let stage = parts.next()?.parse().ok()?;
        let field = parts.next()?.to_string();
        (!field.is_empty() && field.len() <= 64).then_some(Self {
            anchor: Some(UseKey {
                source,
                field,
                stage,
            }),
            skip,
        })
    }

    /// The cursor as an address carries it.
    pub fn token(&self) -> String {
        match &self.anchor {
            Some(key) => format!(
                "{}.{}.{}.{}",
                self.skip,
                key.source.simple(),
                key.stage.simple(),
                key.field
            ),
            None => self.skip.to_string(),
        }
    }
}

/// One use the reader may see.
#[derive(Debug, Clone, Serialize)]
pub struct UseRow {
    /// The item that uses it.
    pub source: Uuid,
    /// Its title, which the reader may view.
    pub title: String,
    /// The field that holds it.
    pub field: String,
    /// Whether the row is of an open stage revision or an item made in a stage.
    pub staged: bool,
    /// Whether the item is published on Live.
    pub published: bool,
    /// Where the item is seen, when it has a page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// One page of "used in".
#[derive(Debug, Clone, Default, Serialize)]
pub struct UsedInPage {
    /// The rows the reader may see, in key order.
    pub rows: Vec<UseRow>,
    /// Where the next page starts, when there is one.
    #[serde(skip)]
    pub next: Option<UseCursor>,
    /// How many rows of this page the reader may not see.
    pub hidden: usize,
}

/// A page of the uses of `media` from `after` that `viewer` may see: `limit`
/// rows read by keyset on the primary key from the cursor's anchor (the rows
/// it skips are read and dropped, never an `OFFSET`), and the items they name
/// read by theirs. A row whose item the viewer may not view is counted in
/// `hidden` and not shown. The next cursor is anchored on the last row shown,
/// so it never names one the viewer may not view.
///
/// # Errors
///
/// A statement's or an access check's failure.
pub async fn used_in(
    state: &AppState,
    viewer: &UserContext,
    media: Uuid,
    after: Option<&UseCursor>,
    limit: usize,
) -> Result<UsedInPage> {
    let start = after.cloned().unwrap_or_default();
    let (source, field, stage) = match &start.anchor {
        Some(k) => (Some(k.source), Some(k.field.clone()), Some(k.stage)),
        None => (None, None, None),
    };
    let rows: Vec<(Uuid, String, Uuid, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT source_id, field, stage_id, source_live_published FROM item_reference \
         WHERE target_id = $1 \
           AND ($2::uuid IS NULL OR (source_id, field, stage_id) > ($2, $3::varchar, $4)){} \
         ORDER BY source_id, field, stage_id LIMIT $5",
        crate::tenant_scope::sql_filter("tenant_id")
    )))
    .bind(media)
    .bind(source)
    .bind(field)
    .bind(stage)
    .bind(i64::try_from(start.skip + limit + 1).unwrap_or(i64::MAX))
    .fetch_all(state.db())
    .await
    .context("failed to read a page of a media item's uses")?;
    let rows: Vec<_> = rows.into_iter().skip(start.skip).collect();
    let more = rows.len() > limit;
    let rows: Vec<_> = rows.into_iter().take(limit).collect();
    let ids: Vec<Uuid> = rows
        .iter()
        .map(|(s, ..)| *s)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let items: HashMap<Uuid, Item> = Item::find_by_ids(state.db(), &ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let mut may_view: HashMap<Uuid, bool> = HashMap::new();
    for (id, item) in &items {
        let allowed = state.items().check_access(item, "view", viewer).await?;
        may_view.insert(*id, allowed);
    }
    let mut page = UsedInPage::default();
    // The last row shown, and how many rows were read past it.
    let mut last: Option<UseKey> = None;
    let mut past = 0;
    for (source, field, stage, published) in rows {
        match items.get(&source) {
            Some(item) if may_view.get(&source).copied().unwrap_or(false) => {
                last = Some(UseKey {
                    source,
                    field: field.clone(),
                    stage,
                });
                past = 0;
                page.rows.push(UseRow {
                    source,
                    title: item.title.clone(),
                    field,
                    staged: stage != LIVE_STAGE_ID,
                    published,
                    link: (item.kind == crate::content::kind::CONTENT_CODE)
                        .then(|| format!("/item/{source}")),
                });
            }
            _ => {
                page.hidden += 1;
                past += 1;
            }
        }
    }
    page.next = more.then(|| match last {
        Some(anchor) => UseCursor {
            anchor: Some(anchor),
            skip: past,
        },
        None => UseCursor {
            anchor: start.anchor,
            skip: start.skip + past,
        },
    });
    Ok(page)
}

/// Up to [`NAMED_USERS`] items that use `media` and `viewer` may view, each
/// once: what a confirmation or a refusal names. Reads the first pages of
/// [`used_in`] until it has them, at most `pages`: a bulk confirmation, which
/// names them for up to fifty media items, reads one each.
///
/// # Errors
///
/// A statement's or an access check's failure.
pub async fn named_users(
    state: &AppState,
    viewer: &UserContext,
    media: Uuid,
    pages: usize,
) -> Result<Vec<UseRow>> {
    let mut named: Vec<UseRow> = Vec::new();
    let mut seen = HashSet::new();
    let mut after: Option<UseCursor> = None;
    for _ in 0..pages.max(1) {
        let page = used_in(state, viewer, media, after.as_ref(), USED_IN_PER_PAGE).await?;
        for row in page.rows {
            if named.len() < NAMED_USERS && seen.insert(row.source) {
                named.push(row);
            }
        }
        match page.next {
            Some(next) if named.len() < NAMED_USERS => after = Some(next),
            _ => break,
        }
    }
    Ok(named)
}

/// Why [`delete`] did not delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// No media item of the site has the id.
    NotFound,
    /// The actor may not delete it.
    Denied,
    /// It is used, and the delete was not forced by a holder of `administer
    /// media`.
    Used(Uses),
}

/// What [`delete`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Deleted {
    /// The media item deleted.
    pub id: Uuid,
    /// How many of its files went from storage.
    pub files: usize,
}

/// The error a delete of a media item that is used answers when it did not go
/// through [`delete`] with the force a holder of `administer media` gives:
/// the generic item delete, its tool, a plugin's delete or the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaInUse(pub Uses);

impl std::fmt::Display for MediaInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the media item is in use by a published item or an open stage revision; \
             delete it from the media library",
        )
    }
}

impl std::error::Error for MediaInUse {}

/// What `ItemService::delete_media` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaDelete {
    /// The item is gone, and with it the rows of its files, whose addresses
    /// are queued for erasure (`pending_file_erasure`).
    Deleted(Vec<String>),
    /// A use blocks it, and it was not forced.
    Used(Uses),
    /// No media item of the site has the id.
    Gone,
}

/// Whether `viewer` may force the delete of a used media item.
pub fn may_force(viewer: &UserContext) -> bool {
    viewer.is_admin() || viewer.can(ADMINISTER_MEDIA)
}

/// Delete the media item `id` as `viewer`: refused while a published Live item
/// or an open stage revision uses it, unless `force` and the viewer holds
/// `administer media`. The item goes through `ItemService::delete_media`,
/// whose transaction holds the media item's row while it checks the uses
/// again, so no reference is added between the check and the delete, and
/// takes the rows of its files with it, their addresses queued for erasure.
/// The bytes, with their derivatives, are then erased from `FileStorage`; one
/// that fails stays queued and the file cleanup tries it again.
///
/// # Errors
///
/// A statement's, an access check's or the delete's failure.
pub async fn delete(
    state: &AppState,
    viewer: &UserContext,
    id: Uuid,
    force: bool,
) -> Result<std::result::Result<Deleted, Refused>> {
    let Some(item) = state.items().load_shown(id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if item.kind != crate::content::kind::MEDIA_CODE {
        return Ok(Err(Refused::NotFound));
    }
    if !state.items().check_access(&item, "delete", viewer).await? {
        return Ok(Err(Refused::Denied));
    }
    let forced = force && may_force(viewer);
    let uris = match state
        .items()
        .delete_media(&item, viewer, forced, true)
        .await?
    {
        MediaDelete::Deleted(uris) => uris,
        MediaDelete::Used(uses) => return Ok(Err(Refused::Used(uses))),
        MediaDelete::Gone => return Ok(Err(Refused::NotFound)),
    };
    let files = match state.files().erase_pending_uris(&uris).await {
        Ok(erased) => erased,
        Err(e) => {
            tracing::warn!(item_id = %id, error = %format!("{e:#}"), "a deleted media item's files stay queued for erasure");
            0
        }
    };
    Ok(Ok(Deleted { id, files }))
}

/// Queue the purge of the pages of the items that use `media`, each one's
/// tag, through the edge cache's queue ([`crate::edge_cache::purge`]), which
/// its drain empties. The distinct sources are read up to one past what that
/// queue names ([`crate::edge_cache::MAX_PENDING_TAGS`]): past it the queue
/// asks for everything, as it does for any write that changes that many.
///
/// # Errors
///
/// The statement's failure.
pub async fn purge_users(conn: &mut sqlx::PgConnection, media: Uuid) -> Result<()> {
    crate::edge_cache::purge(user_tags(conn, media).await?);
    Ok(())
}

/// The tags [`purge_users`] queues, read on the caller's connection: the delete
/// reads them in its transaction, before the rows go, and queues them once it
/// commits.
///
/// # Errors
///
/// The statement's failure.
pub async fn user_tags(conn: &mut sqlx::PgConnection, media: Uuid) -> Result<HashSet<String>> {
    let sources: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT source_id FROM item_reference WHERE target_id = $1 \
         ORDER BY source_id LIMIT $2",
    )
    .bind(media)
    .bind(i64::try_from(crate::edge_cache::MAX_PENDING_TAGS + 1).unwrap_or(i64::MAX))
    .fetch_all(conn)
    .await
    .context("failed to read the items that use a media item")?;
    Ok(sources
        .into_iter()
        .map(crate::edge_cache::tags::item_tag)
        .collect())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_reads_back_what_it_writes() {
        let cursor = UseCursor {
            anchor: Some(UseKey {
                source: Uuid::now_v7(),
                field: "field_image.x".to_string(),
                stage: LIVE_STAGE_ID,
            }),
            skip: 3,
        };
        assert_eq!(UseCursor::parse(&cursor.token()), Some(cursor));
        let unanchored = UseCursor {
            anchor: None,
            skip: 20,
        };
        assert_eq!(UseCursor::parse(&unanchored.token()), Some(unanchored));
        assert_eq!(UseCursor::parse("100001"), None);
        assert_eq!(UseCursor::parse("nonsense"), None);
        assert_eq!(UseCursor::parse(""), None);
    }

    #[test]
    fn only_published_and_staged_uses_block() {
        let draft = Uses {
            unpublished: true,
            ..Uses::default()
        };
        assert!(!draft.blocks() && draft.any());
        assert!(
            Uses {
                staged: true,
                ..Uses::default()
            }
            .blocks()
        );
    }
}
