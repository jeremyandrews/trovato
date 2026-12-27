//! Comments as items (BG11 part 8): what [`ItemService`] does with an item of
//! kind `comment`.
//!
//! A comment item is on another item, its host (`item.host_id`), at a place in
//! the host's thread (`item.thread`). Its title is the subject, its `body`
//! field the text, its `parent` field the comment it answers. The comment
//! routes still write the `comment` table; the move of what is stored there is
//! the next part of the work.
//!
//! ## Thread keys
//!
//! A key has one segment per level, joined by `.`; a segment is a length digit
//! and a base 36 number of that many digits ([`segment`]), so keys compared
//! byte by byte sort into thread order: `1a` < `1a.10` < `1a.11` < `1b`. A
//! comment's key starts every key below it, so its replies at every level are
//! the range from `key` to `key/` (`/` sorts right after `.`).
//!
//! ## The lock
//!
//! A write that places, counts or removes comments first locks the host's row
//! (`FOR KEY SHARE`, so it is not deleted meanwhile) and then its `comments`
//! count in the aggregate store ([`crate::aggregate::COMMENTS`]), scope `all`,
//! which it updates anyway. Only then does it read keys, so two replies never
//! get one key, and a reply to a comment being deleted either finds its parent
//! gone or is in the range the delete takes. Every such write takes the two
//! locks in this order, after the row of the account that writes
//! (`hold_writer`) and before any comment's own row. The erasure of an
//! account does the same for every item it commented on
//! (`hold_hosts_of_author`).
//!
//! What a write reads under the lock is bounded by the replies of the one
//! comment it is about: a new comment reads a few index entries; a change of
//! status and a delete read every key under the comment, to count those a
//! visitor sees.
//!
//! ## Counts
//!
//! `all` is every comment item of the host. `public` is those a visitor of the
//! host sees: published, with every comment above them published. A comment
//! whose parent row is gone (its replies wait for the queue, below) counts as
//! hidden, here and in the reads.
//!
//! ## Deletes
//!
//! Deleting a comment deletes its replies. Up to [`DELETE_AT_ONCE`] rows go in
//! the request's own transaction. Past that the comment itself goes, which
//! hides every reply at once, and the replies go in batches from the kernel
//! queue ([`QUEUE_PLUGIN`], `CronService::drain_comment_deletes`).

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use tracing::{debug, info};
use uuid::Uuid;

use super::comment_settings::{CommentMode, CommentSettings, MAX_PER_PAGE, effective_mode};
use super::item_checks::{LinkTargets, Titles};
use super::item_service::ItemService;
use super::kind::{COMMENT_CODE, COMMENT_KIND};
use crate::aggregate::{self, ALL, COMMENTS, Delta, PUBLIC};
use crate::models::comment::{CommentStatus, normalize_subject};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Comment, CreateItem, Item, ItemType, UpdateItem};
use crate::tap::UserContext;

/// The type of a comment item: the one the kernel seeds. A site that had a
/// type of its own by this name has no comment items.
pub const COMMENT_TYPE: &str = "comment";

/// The field holding the comment's text and its format.
const BODY: &str = "body";
/// The field naming the comment this one answers.
const PARENT: &str = "parent";
/// The field marking an erased comment kept for its replies.
const TOMBSTONE: &str = "tombstone";
/// The text format of a comment that names none.
const DEFAULT_FORMAT: &str = "filtered_html";

/// The most comments one request deletes: a comment with more replies leaves
/// them to the queue.
pub const DELETE_AT_ONCE: i64 = 10_000;

/// How many replies one queue batch deletes, each batch in a transaction of
/// its own.
const DELETE_BATCH: i64 = 1_000;

/// How many batches one queue job deletes before it leaves the rest to the
/// next.
const BATCHES_PER_JOB: usize = 10;

/// The longest thread key, in bytes. An index entry holds about 2,700; a key
/// past this is some hundreds of levels deep.
const MAX_KEY: usize = 2_000;

/// How many times a page reads on past hidden comments before it is returned
/// short, with a cursor to go on from.
const MAX_ROUNDS: usize = 10;

/// The reserved queue owner of the deletes a request leaves behind.
pub const QUEUE_PLUGIN: &str = "__kernel_comment_delete";
/// The one queue of [`QUEUE_PLUGIN`].
pub const QUEUE_NAME: &str = "comment_delete";

// ---------------------------------------------------------------------------
// What is written and read
// ---------------------------------------------------------------------------

/// A comment to post. Its author is whoever posts it, and its status what the
/// site's settings give that author.
#[derive(Debug, Clone)]
pub struct NewComment {
    /// The item it is on.
    pub host_id: Uuid,
    /// The comment it answers, on the same item.
    pub parent_id: Option<Uuid>,
    /// Its subject, plain text; empty is none.
    pub subject: Option<String>,
    /// Its text.
    pub body: Option<String>,
    /// The text format of `body`; the comment default when `None`.
    pub body_format: Option<String>,
}

/// An edit of a comment: what is `None` stays as it is.
pub use crate::models::UpdateComment as CommentChange;

/// A comment item, as a comment of the `comment` table reads: the same values
/// under the same names, which is also what plugins are sent.
#[derive(Debug, Clone, Serialize)]
pub struct CommentItem {
    /// The comment.
    #[serde(flatten)]
    pub comment: Comment,
    /// Its thread key.
    pub thread: String,
}

/// Why a comment write was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentRefused {
    /// No such item, or one the writer may not see.
    HostNotFound,
    /// The host takes no comments.
    Closed,
    /// No such comment to answer.
    ParentNotFound,
    /// The comment to answer is on another item.
    ParentElsewhere,
    /// The writer may not do this.
    Denied,
    /// The thread is as deep as a key can say.
    TooDeep,
    /// Comments are Live only: not on an item in a stage, not saved in one.
    LiveOnly,
    /// A comment written without its host: only
    /// [`ItemService::create_comment`] makes one.
    NoHost,
    /// A comment's author and date are not edited.
    Fixed,
    /// Not one of the four comment statuses.
    UnknownStatus,
    /// The type `comment` is not the kernel's: this site named a type of its
    /// own so.
    NoCommentType,
}

impl std::fmt::Display for CommentRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::HostNotFound => "Item not found",
            Self::Closed => "Comments are closed for this item",
            Self::ParentNotFound => "Parent comment not found",
            Self::ParentElsewhere => "Parent comment is on a different item",
            Self::Denied => "access denied",
            Self::TooDeep => "This thread takes no deeper reply",
            Self::LiveOnly => "Comments are not part of a stage",
            Self::NoHost => "A comment is posted on an item",
            Self::Fixed => "A comment's author and date cannot be changed",
            Self::UnknownStatus => "Not a comment status",
            Self::NoCommentType => "This site has no comment type",
        })
    }
}

impl std::error::Error for CommentRefused {}

/// The order a thread is read in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadOrder {
    /// Threaded, the oldest top level comment first.
    OldestFirst,
    /// Threaded, the newest top level comment first; the replies under each in
    /// the order they were written.
    NewestFirst,
    /// Every comment by date, whatever it answers.
    Flat {
        /// The newest first.
        newest_first: bool,
    },
}

/// Where a page of a thread ended: the next one starts after it. One of
/// another order's is read as no cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadCursor {
    /// Oldest first: the last key read.
    Key(String),
    /// Newest first: the top level comment being read, and the last key read
    /// in it.
    Root {
        /// The top level comment's key.
        root: String,
        /// The last key read in it.
        last: String,
    },
    /// Flat: the last comment read.
    Date {
        /// When it was created.
        created: i64,
        /// Its id.
        id: Uuid,
    },
}

/// A page of a thread.
#[derive(Debug, Clone, Default)]
pub struct ThreadPage {
    /// The comments a visitor of the host sees, in order. A page can be short,
    /// or empty, with more to come: one that read past many hidden comments.
    pub comments: Vec<CommentItem>,
    /// Where the next page starts; `None` at the end of the thread. A page
    /// that ends exactly at the end does not know it, and the next is empty.
    pub next: Option<ThreadCursor>,
}

/// A comment's row, as the reads select it ([`COLUMNS`]).
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    host_id: Uuid,
    author_id: Uuid,
    title: String,
    fields: Value,
    status: i16,
    created: i64,
    changed: i64,
    thread: String,
}

/// The columns of [`Row`], of the row named `r`.
const COLUMNS: &str = "r.id, r.host_id, r.author_id, r.title, r.fields, r.status, r.created, \
     r.changed, r.thread";

impl From<Row> for CommentItem {
    fn from(row: Row) -> Self {
        let text = |key: &str| row.fields[BODY][key].as_str().map(str::to_string);
        let mut parents = BTreeSet::new();
        super::references::ids_in(&row.fields[PARENT], &mut parents);
        Self {
            comment: Comment {
                id: row.id,
                item_id: row.host_id,
                parent_id: parents.pop_first(),
                author_id: row.author_id,
                subject: normalize_subject(Some(&row.title)),
                body: text("value").unwrap_or_default(),
                body_format: text("format").unwrap_or_else(|| DEFAULT_FORMAT.to_string()),
                status: row.status,
                created: row.created,
                changed: row.changed,
                tombstone: row.fields[TOMBSTONE] == Value::Bool(true),
                // A key of at most `MAX_KEY` bytes has fewer levels than this.
                depth: i16::try_from(row.thread.matches('.').count()).unwrap_or(i16::MAX),
            },
            thread: row.thread,
        }
    }
}

/// The `body` field of a comment.
fn body_value(text: &str, format: &str) -> Value {
    json!({ "value": text, "format": format })
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// The segment of the `n`th comment of a level: a length digit and `n` in base
/// 36, so segments compare as their numbers do.
pub fn segment(mut n: u64) -> String {
    let mut digits = Vec::new();
    loop {
        // A remainder of 36 is a base 36 digit.
        digits.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    let mut out = digits.len().to_string();
    out.extend(digits.iter().rev());
    out
}

/// The number a segment holds.
fn number(segment: &str) -> Option<u64> {
    u64::from_str_radix(segment.get(1..)?, 36).ok()
}

/// The largest number of a level: nine base 36 digits, whose length is still
/// one digit.
const MAX_NUMBER: u64 = 101_559_956_668_415;

/// The key after `greatest` at the level below `parent` (the top level when
/// `None`), `greatest` being any key at that level or below it.
fn next_key(parent: Option<&str>, greatest: Option<&str>) -> Result<String> {
    let level = parent.map_or(0, |p| p.split('.').count());
    let last = match greatest {
        None => 0,
        Some(key) => key
            .split('.')
            .nth(level)
            .and_then(number)
            .with_context(|| format!("the thread key '{key}' cannot be read"))?,
    };
    if last >= MAX_NUMBER {
        return Err(CommentRefused::TooDeep.into());
    }
    let own = segment(last + 1);
    let key = match parent {
        Some(parent) => format!("{parent}.{own}"),
        None => own,
    };
    if key.len() > MAX_KEY {
        return Err(CommentRefused::TooDeep.into());
    }
    Ok(key)
}

/// The keys of the comments above `key`, the top level one first.
fn ancestors(key: &str) -> impl Iterator<Item = &str> {
    key.match_indices('.').map(|(at, _)| &key[..at])
}

/// Counts the comments of a run of keys in thread order that a visitor sees:
/// published, under published ones alone.
#[derive(Default)]
struct Visible {
    /// The visible comments the current one is under, the nearest last.
    above: Vec<String>,
    /// How many of the comments given were visible.
    count: i64,
    /// How many were given.
    all: i64,
}

impl Visible {
    /// A count of what is under `root`, itself visible and not counted.
    fn under(root: &str) -> Self {
        Self {
            above: vec![root.to_string()],
            ..Self::default()
        }
    }

    fn add(&mut self, key: String, status: i16) {
        self.all += 1;
        let parent = key.rsplit_once('.').map(|(parent, _)| parent);
        while self
            .above
            .last()
            .is_some_and(|k| parent.is_none_or(|p| p != k && !p.starts_with(&format!("{k}."))))
        {
            self.above.pop();
        }
        let seen = parent.is_none_or(|p| self.above.last().is_some_and(|k| k == p));
        if seen && status == CommentStatus::Published.as_i16() {
            self.count += 1;
            self.above.push(key);
        }
    }
}

// ---------------------------------------------------------------------------
// Under the lock
// ---------------------------------------------------------------------------

/// Hold the row of the account that writes, before anything else: the rows a
/// comment write adds refer to it, and an erasure of the account holds it
/// while it waits for the counts this write is about to lock. `false` when
/// there is no such account.
async fn hold_writer(conn: &mut PgConnection, user: &UserContext) -> Result<bool> {
    let held: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
        .bind(user.id)
        .fetch_optional(conn)
        .await
        .context("failed to hold a comment's writer")?;
    Ok(held.is_some())
}

/// A host whose row is held.
#[derive(sqlx::FromRow)]
struct Held {
    stage_id: Uuid,
    tenant_id: Uuid,
}

/// Hold the host's row, so that it is not deleted before the caller commits.
/// `None` when the site has no such item. It may be on any stage: one moved
/// off Live keeps its comments.
async fn hold_host(conn: &mut PgConnection, host: Uuid) -> Result<Option<Held>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT stage_id, tenant_id FROM item WHERE id = $1 AND kind <> 1{} FOR KEY SHARE",
        crate::tenant_scope::sql_filter("tenant_id")
    )))
    .bind(host)
    .fetch_optional(conn)
    .await
    .context("failed to hold the comment's host")
}

/// Hold every item account `author` has comments on, and then lock their
/// counts, in id order, for an erasure that is about to lock and delete those
/// comments. On every site, as an erasure is. The caller holds the account's
/// row, so it writes no further comment.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn hold_hosts_of_author(
    conn: &mut PgConnection,
    author: Uuid,
) -> Result<Vec<Uuid>> {
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(author)
        .execute(&mut *conn)
        .await
        .context("failed to hold the account being erased")?;
    let hosts: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM item WHERE id IN \
         (SELECT host_id FROM item WHERE author_id = $1 AND kind = 1) \
         ORDER BY id FOR KEY SHARE",
    )
    .bind(author)
    .fetch_all(&mut *conn)
    .await
    .context("failed to hold the items an account commented on")?;
    for host in &hosts {
        lock_counts(conn, *host).await?;
    }
    Ok(hosts)
}

/// Lock the host's count for a write that does not know yet what it adds.
async fn lock_counts(conn: &mut PgConnection, host: Uuid) -> Result<()> {
    let key = host.to_string();
    sqlx::query(
        "INSERT INTO item_aggregate (name, key, scope, value) VALUES ($1, $2, $3, 0) \
         ON CONFLICT (name, key, scope) DO NOTHING",
    )
    .bind(COMMENTS)
    .bind(&key)
    .bind(ALL)
    .execute(&mut *conn)
    .await
    .context("failed to claim a comment count")?;
    sqlx::query(
        "SELECT 1 FROM item_aggregate WHERE name = $1 AND key = $2 AND scope = $3 FOR UPDATE",
    )
    .bind(COMMENTS)
    .bind(&key)
    .bind(ALL)
    .execute(conn)
    .await
    .context("failed to lock a comment count")?;
    Ok(())
}

/// Move the host's counts.
async fn move_counts(conn: &mut PgConnection, host: Uuid, public: i64, all: i64) -> Result<()> {
    aggregate::apply(
        conn,
        &[
            Delta::new(COMMENTS, host.to_string(), PUBLIC, public),
            Delta::new(COMMENTS, host.to_string(), ALL, all),
        ],
    )
    .await
}

/// The place of comment `id` and its status, as stored: `(host, key, status)`.
async fn place_of(conn: &mut PgConnection, id: Uuid) -> Result<Option<(Uuid, String, i16)>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT host_id, thread, status FROM item WHERE id = $1 AND kind = 1 \
         AND host_id IS NOT NULL AND thread IS NOT NULL{}",
        crate::tenant_scope::sql_filter("tenant_id")
    )))
    .bind(id)
    .fetch_optional(conn)
    .await
    .context("failed to read a comment's place")
}

/// Whether every comment above `key` is there, and whether each is published.
async fn above(conn: &mut PgConnection, host: Uuid, key: &str) -> Result<(bool, bool)> {
    let keys: Vec<&str> = ancestors(key).collect();
    if keys.is_empty() {
        return Ok((true, true));
    }
    let statuses: Vec<i16> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT status FROM item WHERE host_id = $1 AND kind = 1 AND thread = ANY($2){}",
        crate::tenant_scope::sql_filter("tenant_id")
    )))
    .bind(host)
    .bind(&keys)
    .fetch_all(conn)
    .await
    .context("failed to read the comments above one")?;
    let there = statuses.len() == keys.len();
    let published = CommentStatus::Published.as_i16();
    Ok((there, there && statuses.iter().all(|s| *s == published)))
}

/// How many comments under `key` a visitor would see, were `key` itself seen.
async fn visible_below(conn: &mut PgConnection, host: Uuid, key: &str) -> Result<i64> {
    use tokio_stream::StreamExt as _;
    let sql = format!(
        "SELECT thread, status FROM item WHERE host_id = $1 AND kind = 1 \
         AND thread > $2 AND thread < $2 || '/'{} ORDER BY thread",
        crate::tenant_scope::sql_filter("tenant_id")
    );
    let mut rows = sqlx::query_as::<_, (String, i16)>(AssertSqlSafe(sql))
        .bind(host)
        .bind(key)
        .fetch(conn);
    let mut visible = Visible::under(key);
    while let Some(row) = rows.next().await {
        let (key, status) = row.context("failed to read the replies to a comment")?;
        visible.add(key, status);
    }
    Ok(visible.count)
}

/// The host's count in `scope`, from its comments: what a rebuild writes. Read
/// on whichever site the host is, as a rebuild is.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn count_source(conn: &mut PgConnection, host: Uuid, scope: &str) -> Result<i64> {
    if scope == ALL {
        return sqlx::query_scalar("SELECT count(*) FROM item WHERE host_id = $1 AND kind = 1")
            .bind(host)
            .fetch_one(conn)
            .await
            .context("failed to count a host's comments");
    }
    Ok(count_thread(conn, host).await?.count)
}

/// Both counts of the host, from one read of its keys in order.
async fn count_thread(conn: &mut PgConnection, host: Uuid) -> Result<Visible> {
    use tokio_stream::StreamExt as _;
    let mut rows = sqlx::query_as::<_, (String, i16)>(
        "SELECT thread, status FROM item WHERE host_id = $1 AND kind = 1 \
         AND thread IS NOT NULL ORDER BY thread",
    )
    .bind(host)
    .fetch(conn);
    let mut visible = Visible::default();
    while let Some(row) = rows.next().await {
        let (key, status) = row.context("failed to read a host's comments")?;
        visible.add(key, status);
    }
    Ok(visible)
}

/// Remove the counts of items `ids`, which the caller's transaction has just
/// deleted. After the delete, not before: it waited for every comment write
/// that held a host, and one that comes later finds the host gone.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn release_hosts(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = ids.iter().map(Uuid::to_string).collect();
    sqlx::query("DELETE FROM item_aggregate WHERE name = $1 AND key = ANY($2)")
        .bind(COMMENTS)
        .bind(&keys)
        .execute(conn)
        .await
        .context("failed to remove the comment counts of deleted items")?;
    Ok(())
}

/// Count the comments of `hosts` again inside the caller's transaction, which
/// removed some of them past [`ItemService::delete_comment`] and holds their
/// counts ([`hold_hosts_of_author`]). A host that went too has none.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn recount(conn: &mut PgConnection, hosts: &[Uuid]) -> Result<()> {
    if hosts.is_empty() {
        return Ok(());
    }
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = ANY($1) ORDER BY id")
        .bind(hosts)
        .fetch_all(&mut *conn)
        .await
        .context("failed to read the items left to count")?;
    for host in left {
        let counted = count_thread(conn, host).await?;
        for (scope, value) in [(ALL, counted.all), (PUBLIC, counted.count)] {
            sqlx::query(
                "INSERT INTO item_aggregate (name, key, scope, value) VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (name, key, scope) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(COMMENTS)
            .bind(host.to_string())
            .bind(scope)
            .bind(value)
            .execute(&mut *conn)
            .await
            .context("failed to write a comment count")?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading a thread
// ---------------------------------------------------------------------------

/// The statement of one page's read, on the request's site.
///
/// Its parameters are the host (`$1`), the cursor's values in the order
/// [`ThreadCursor`] declares them, and how many rows to read. Each reads that
/// many rows of one range of a partial index: `idx_item_comment_thread`, or
/// `idx_item_comment_flat`. The newest first read goes from one top level
/// comment to the next by `idx_item_comment_roots`, one key each, and reads
/// what is under each up to what the page still wants.
pub fn thread_sql(order: ThreadOrder) -> String {
    let site = crate::tenant_scope::sql_filter("r.tenant_id");
    match order {
        ThreadOrder::OldestFirst => format!(
            "SELECT {COLUMNS} FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
             AND r.thread > $2::text{site} ORDER BY r.thread LIMIT $3"
        ),
        ThreadOrder::Flat { newest_first } => {
            let (past, by) = if newest_first {
                ("<", "DESC")
            } else {
                (">", "ASC")
            };
            format!(
                "SELECT {COLUMNS} FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
                 AND (r.created, r.id) {past} ($2::bigint, $3::uuid){site} \
                 ORDER BY r.created {by}, r.id {by} LIMIT $4"
            )
        }
        // `taken` is what the steps before this one read: a step's own page is
        // named once, or the planner would read it once per mention.
        ThreadOrder::NewestFirst => format!(
            "WITH RECURSIVE walk(step, root, taken, page) AS ( \
                 SELECT 0, $2::text COLLATE \"C\", 0, ARRAY( \
                     SELECT r FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
                     AND r.thread > $3::text AND r.thread < $2::text || '/'{site} \
                     ORDER BY r.thread LIMIT $4) \
                 UNION ALL \
                 SELECT w.step + 1, next.thread, w.taken + cardinality(w.page), ARRAY( \
                     SELECT r FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
                     AND r.thread >= next.thread AND r.thread < next.thread || '/'{site} \
                     ORDER BY r.thread LIMIT $4 - w.taken - cardinality(w.page)) \
                 FROM walk w \
                 CROSS JOIN LATERAL ( \
                     SELECT r.thread FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
                     AND strpos(r.thread, '.') = 0 AND r.thread < w.root{site} \
                     ORDER BY r.thread DESC LIMIT 1) next \
                 WHERE w.taken + cardinality(w.page) < $4 \
             ) \
             SELECT {COLUMNS} FROM walk w \
             CROSS JOIN LATERAL unnest(w.page) WITH ORDINALITY AS r \
             ORDER BY w.step, r.ordinality"
        ),
    }
}

/// The cursor a page of `order` is read from: `after`, or the start of the
/// thread.
pub fn start_of(order: ThreadOrder, after: Option<&ThreadCursor>) -> ThreadCursor {
    match (order, after) {
        (ThreadOrder::OldestFirst, Some(c @ ThreadCursor::Key(_)))
        | (ThreadOrder::NewestFirst, Some(c @ ThreadCursor::Root { .. }))
        | (ThreadOrder::Flat { .. }, Some(c @ ThreadCursor::Date { .. })) => c.clone(),
        (ThreadOrder::OldestFirst, _) => ThreadCursor::Key(String::new()),
        // `~` sorts after every key, so nothing is in it and every top level
        // comment is before it.
        (ThreadOrder::NewestFirst, _) => ThreadCursor::Root {
            root: "~".to_string(),
            last: "~".to_string(),
        },
        (ThreadOrder::Flat { newest_first: true }, _) => ThreadCursor::Date {
            created: i64::MAX,
            id: Uuid::max(),
        },
        (
            ThreadOrder::Flat {
                newest_first: false,
            },
            _,
        ) => ThreadCursor::Date {
            created: i64::MIN,
            id: Uuid::nil(),
        },
    }
}

/// The cursor after `row`, or past everything under the hidden comment
/// `hidden` the row is under, where the order lets a read skip it.
fn past(order: ThreadOrder, row: &Row, hidden: Option<&str>) -> ThreadCursor {
    let last = match hidden {
        Some(hidden) => format!("{hidden}/"),
        None => row.thread.clone(),
    };
    match order {
        ThreadOrder::OldestFirst => ThreadCursor::Key(last),
        ThreadOrder::NewestFirst => ThreadCursor::Root {
            root: row.thread.split('.').next().unwrap_or_default().to_string(),
            last,
        },
        ThreadOrder::Flat { .. } => ThreadCursor::Date {
            created: row.created,
            id: row.id,
        },
    }
}

/// A page of host `host`'s thread, for a reader who may see the host: at most
/// `limit` comments after `after`, in `order`, those a visitor sees.
///
/// A comment that is not published, and every one under it, is left out, on
/// whatever page it falls: the comments above a page's rows are read by their
/// keys, one per level. The read takes `limit` rows; when hidden comments leave
/// it short it reads on, past the whole of a hidden comment's replies where the
/// order allows, up to ten times, and is then returned short.
///
/// # Errors
///
/// A statement's failure.
pub async fn read_thread(
    pool: &PgPool,
    host: Uuid,
    order: ThreadOrder,
    after: Option<&ThreadCursor>,
    limit: usize,
) -> Result<ThreadPage> {
    let limit = limit.clamp(1, MAX_PER_PAGE);
    let published = CommentStatus::Published.as_i16();
    let sql = thread_sql(order);
    let mut cursor = start_of(order, after);
    let mut page = ThreadPage::default();
    for _ in 0..MAX_ROUNDS {
        let query = sqlx::query_as::<_, Row>(AssertSqlSafe(sql.clone())).bind(host);
        let rows = match &cursor {
            ThreadCursor::Key(key) => query.bind(key),
            ThreadCursor::Root { root, last } => query.bind(root).bind(last),
            ThreadCursor::Date { created, id } => query.bind(created).bind(id),
        }
        .bind(limit as i64)
        .fetch_all(pool)
        .await
        .context("failed to read a page of comments")?;
        let last_page = rows.len() < limit;

        // The comments above the page's rows that are not on the page.
        let mut shown: HashMap<String, bool> = rows
            .iter()
            .map(|r| (r.thread.clone(), r.status == published))
            .collect();
        let elsewhere: BTreeSet<&str> = rows
            .iter()
            .flat_map(|r| ancestors(&r.thread))
            .filter(|key| !shown.contains_key(*key))
            .collect();
        if !elsewhere.is_empty() {
            let elsewhere: Vec<&str> = elsewhere.into_iter().collect();
            let found: Vec<(String, i16)> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT thread, status FROM item WHERE host_id = $1 AND kind = 1 \
                 AND thread = ANY($2){}",
                crate::tenant_scope::sql_filter("tenant_id")
            )))
            .bind(host)
            .bind(&elsewhere)
            .fetch_all(pool)
            .await
            .context("failed to read the comments above a page")?;
            shown.extend(found.into_iter().map(|(key, s)| (key, s == published)));
        }

        for row in rows {
            // One that is not there hides what is under it, as one that is
            // not published does.
            let hidden = ancestors(&row.thread)
                .chain(std::iter::once(row.thread.as_str()))
                .find(|key| !shown.get(*key).copied().unwrap_or(false));
            cursor = past(order, &row, hidden);
            if hidden.is_none() {
                page.comments.push(row.into());
                if page.comments.len() == limit {
                    page.next = Some(cursor);
                    return Ok(page);
                }
            }
        }
        if last_page {
            return Ok(page);
        }
    }
    page.next = Some(cursor);
    Ok(page)
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// A delete the queue finishes: everything under `key` on `host`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct DeleteJob {
    host: Uuid,
    key: String,
}

impl ItemService {
    /// Post a comment on an item.
    ///
    /// The host must be there, be one `user` may view, be Live and take
    /// comments; the comment it answers must be on the same host; it must
    /// have a subject or a body; and `user` must hold `post comments`. Its
    /// status is what the site gives a new comment of `user`'s: the default,
    /// `skip comment approval` and the trust ladder.
    ///
    /// Plugins hear it as they hear a comment of the `comment` table: through
    /// `tap_comment_insert`, after the commit, and through no item tap.
    ///
    /// # Errors
    ///
    /// [`CommentRefused`] or [`super::InvalidFieldValues`], with nothing
    /// written; or a statement's failure.
    pub async fn create_comment(&self, new: NewComment, user: &UserContext) -> Result<CommentItem> {
        Self::refuse_if_too_deep()?;
        let pool = &self.inner.pool;
        let host = match self.load(new.host_id).await? {
            Some(host)
                if host.kind != COMMENT_CODE && self.check_access(&host, "view", user).await? =>
            {
                host
            }
            _ => return Err(CommentRefused::HostNotFound.into()),
        };
        if host.stage_id != LIVE_STAGE_ID {
            return Err(CommentRefused::LiveOnly.into());
        }
        if self.comment_mode(&host).await? != CommentMode::Open {
            return Err(CommentRefused::Closed.into());
        }
        if let Some(parent) = new.parent_id {
            let mut conn = pool.acquire().await?;
            match place_of(&mut conn, parent).await? {
                None => return Err(CommentRefused::ParentNotFound.into()),
                Some((on, ..)) if on != host.id => {
                    return Err(CommentRefused::ParentElsewhere.into());
                }
                Some(_) => {}
            }
        }

        let title = normalize_subject(new.subject.as_deref()).unwrap_or_default();
        let mut fields = json!({
            BODY: body_value(
                new.body.as_deref().unwrap_or_default(),
                new.body_format.as_deref().unwrap_or(DEFAULT_FORMAT),
            ),
        });
        if let Some(parent) = new.parent_id {
            fields[PARENT] = json!(parent);
        }
        let (refs, _, _, kind) = self
            .checked_file_references(
                COMMENT_TYPE,
                Some(&mut fields),
                None,
                Titles {
                    input: &title,
                    stored: None,
                    status: None,
                    stored_status: None,
                },
                LinkTargets::Now,
            )
            .await?;
        if kind.as_deref() != Some(COMMENT_KIND) {
            return Err(CommentRefused::NoCommentType.into());
        }
        self.authorize_new_file_references(None, &refs, user)
            .await?;
        // Signed in, as the comment routes ask: a visitor's comments would all be
        // one author's, who would soon have earned the trust to skip review.
        if !user.authenticated
            || !crate::access::comment::may_post_comment(&crate::access::ViewerFacts::of(user))
        {
            return Err(CommentRefused::Denied.into());
        }
        let status = self.status_of_new_comment(user).await?;
        let input = CreateItem {
            item_type: COMMENT_TYPE.to_string(),
            title,
            author_id: user.id,
            status: Some(status.as_i16()),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(fields),
            stage_id: Some(LIVE_STAGE_ID),
            language: Some(host.language.clone()),
            log: None,
        };

        let id = Uuid::now_v7();
        let mut tx = pool.begin().await.context("failed to start a comment")?;
        if !hold_writer(&mut tx, user).await? {
            return Err(CommentRefused::Denied.into());
        }
        match hold_host(&mut tx, host.id).await? {
            Some(held) if held.tenant_id != crate::tenant_scope::write_tenant() => {
                return Err(CommentRefused::HostNotFound.into());
            }
            Some(held) if held.stage_id != LIVE_STAGE_ID => {
                return Err(CommentRefused::LiveOnly.into());
            }
            Some(_) => {}
            None => return Err(CommentRefused::HostNotFound.into()),
        }
        // The count this comment adds to is the lock its key is chosen under.
        let asked = std::time::Instant::now();
        move_counts(&mut tx, host.id, 0, 1).await?;
        let locked = std::time::Instant::now();
        let (key, seen) = self.allocate(&mut tx, host.id, new.parent_id).await?;
        Item::create_in(
            &mut tx,
            id,
            input,
            Some(&refs),
            None,
            None,
            None,
            None,
            None,
            Some(crate::models::item::Place::Host(host.id, &key)),
        )
        .await?;
        if seen && status.is_visible() {
            move_counts(&mut tx, host.id, 1, 0).await?;
        }
        tx.commit().await.context("failed to commit a comment")?;
        let micros = |d: std::time::Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        debug!(
            target: "trovato::comment_lock",
            wait_us = micros(locked - asked),
            hold_us = micros(locked.elapsed()),
            "a comment held its host's count"
        );

        let made = self
            .comment(id)
            .await?
            .context("the comment just posted is gone")?;
        self.comment_written("create", "tap_comment_insert", &made.comment, user)
            .await?;
        Ok(made)
    }

    /// The key of a new comment on `host` answering `parent`, and whether
    /// every comment above it is published. Under the host's count's lock.
    async fn allocate(
        &self,
        conn: &mut PgConnection,
        host: Uuid,
        parent: Option<Uuid>,
    ) -> Result<(String, bool)> {
        let site = crate::tenant_scope::sql_filter("tenant_id");
        let Some(parent) = parent else {
            // The last key of the host, at whatever level: its first segment
            // is the last top level one, also when that comment is gone and
            // its replies wait for the queue.
            let greatest: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT thread FROM item WHERE host_id = $1 AND thread IS NOT NULL{site} \
                 ORDER BY thread DESC LIMIT 1"
            )))
            .bind(host)
            .fetch_optional(conn)
            .await
            .context("failed to read the last comment")?;
            return Ok((next_key(None, greatest.as_deref())?, true));
        };
        // Read again, now that nothing can remove it before the commit.
        let (key, status) = match place_of(conn, parent).await? {
            Some((on, key, status)) if on == host => (key, status),
            _ => return Err(CommentRefused::ParentNotFound.into()),
        };
        let (there, published) = above(conn, host, &key).await?;
        if !there {
            // Under a deleted comment, and about to go with it.
            return Err(CommentRefused::ParentNotFound.into());
        }
        let greatest: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT thread FROM item WHERE host_id = $1 \
             AND thread > $2 AND thread < $2 || '/'{site} ORDER BY thread DESC LIMIT 1"
        )))
        .bind(host)
        .bind(&key)
        .fetch_optional(conn)
        .await
        .context("failed to read the last reply")?;
        Ok((
            next_key(Some(&key), greatest.as_deref())?,
            published && status == CommentStatus::Published.as_i16(),
        ))
    }

    /// The status a comment `user` posts gets, by the rules of the comment
    /// routes ([`CommentStatus::for_new_comment`]). The ladder counts what the
    /// author has published in both places comments are stored.
    async fn status_of_new_comment(&self, user: &UserContext) -> Result<CommentStatus> {
        let pool = &self.inner.pool;
        let default = CommentStatus::default_for_new_comments(pool).await;
        let skips = user.can("skip comment approval");
        if !default.awaits_review() || skips {
            return Ok(CommentStatus::for_new_comment(default, skips, 0, None));
        }
        let threshold = CommentStatus::trust_threshold(pool).await;
        let approved = match threshold {
            None => 0,
            Some(threshold) => {
                let items: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT count(*) FROM (SELECT 1 FROM item WHERE author_id = $1 AND kind = 1 \
                     AND status = 1{} LIMIT $2) approved",
                    crate::tenant_scope::sql_filter("tenant_id")
                )))
                .bind(user.id)
                .bind(threshold)
                .fetch_one(pool)
                .await
                .context("failed to count an author's approved comments")?;
                items + Comment::approved_count_for_author(pool, user.id).await?
            }
        };
        Ok(CommentStatus::for_new_comment(
            default, skips, approved, threshold,
        ))
    }

    /// Whether `host` takes comments: its own setting, else its type's.
    async fn comment_mode(&self, host: &Item) -> Result<CommentMode> {
        let row = ItemType::find_by_type(&self.inner.pool, &host.item_type).await?;
        let of_type = CommentSettings::of(row.as_ref().map(|t| &t.settings)).mode;
        Ok(effective_mode(host.comment_mode.as_deref(), of_type))
    }

    /// The comment item `id`, whatever its status; `None` for anything else.
    /// It decides no access.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn comment(&self, id: Uuid) -> Result<Option<CommentItem>> {
        let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM item r WHERE r.id = $1 AND r.kind = 1 \
             AND r.host_id IS NOT NULL AND r.thread IS NOT NULL{}",
            crate::tenant_scope::sql_filter("r.tenant_id")
        )))
        .bind(id)
        .fetch_optional(&self.inner.pool)
        .await
        .context("failed to read a comment")?;
        Ok(row.map(Into::into))
    }

    /// Edit a comment: its subject, its body or its status, each left as it
    /// is when `change` does not name it. `None` when there is no such
    /// comment.
    ///
    /// As with a comment of the `comment` table, `user` needs only the edit
    /// access, a status included, and a change of status alone is not judged
    /// for its subject and body.
    ///
    /// # Errors
    ///
    /// [`CommentRefused`] or [`super::InvalidFieldValues`], with nothing
    /// written; or a statement's failure.
    pub async fn update_comment(
        &self,
        id: Uuid,
        change: CommentChange,
        user: &UserContext,
    ) -> Result<Option<CommentItem>> {
        let Some(item) = self.comment_to_write(id, "edit", user).await? else {
            return Ok(None);
        };
        let edited = |fields: &Value| {
            if change.body.is_none() && change.body_format.is_none() {
                return None;
            }
            let stored = &fields[BODY];
            let mut fields = fields.clone();
            fields[BODY] = body_value(
                change
                    .body
                    .as_deref()
                    .or(stored["value"].as_str())
                    .unwrap_or_default(),
                change
                    .body_format
                    .as_deref()
                    .or(stored["format"].as_str())
                    .unwrap_or(DEFAULT_FORMAT),
            );
            Some(fields)
        };
        let input = UpdateItem {
            title: change
                .subject
                .as_ref()
                .map(|s| normalize_subject(s.as_deref()).unwrap_or_default()),
            status: change.status,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        self.save_comment(&item, input, edited, None, user).await
    }

    /// [`Self::update`] of a comment item: the comment's own update, with the
    /// field gates of an item save.
    pub(super) async fn update_comment_item(
        &self,
        id: Uuid,
        mut input: UpdateItem,
        stage: Option<Uuid>,
        expected: Option<Uuid>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        let Some(item) = self.comment_to_write(id, "edit", user).await? else {
            return Ok(None);
        };
        let elsewhere = |to: Option<Uuid>| to.is_some_and(|to| to != LIVE_STAGE_ID);
        if elsewhere(stage) || elsewhere(input.stage_id) {
            return Err(CommentRefused::LiveOnly.into());
        }
        if input.author_id.is_some_and(|a| a != item.author_id)
            || input.created.is_some_and(|c| c != item.created)
        {
            return Err(CommentRefused::Fixed.into());
        }
        input.promote = None;
        input.sticky = None;
        input.stage_id = None;
        input.title = input
            .title
            .map(|t| normalize_subject(Some(&t)).unwrap_or_default());
        let submitted = self
            .gate_field_writes_for(
                user,
                &item.item_type,
                input.fields.take().as_ref(),
                Some(&item.fields),
                None,
            )
            .await?;
        // What says where it is, and that it was erased, no save changes.
        let edited = |stored: &Value| {
            let mut fields = submitted.clone()?;
            if let Some(fields) = fields.as_object_mut() {
                for kept in [PARENT, TOMBSTONE] {
                    match stored.get(kept) {
                        Some(value) => fields.insert(kept.to_string(), value.clone()),
                        None => fields.remove(kept),
                    };
                }
            }
            Some(fields)
        };
        if self
            .save_comment(&item, input, edited, expected, user)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        self.load(id).await
    }

    /// Whether every comment above comment `id` is there. One under a deleted
    /// comment is deleted too, as far as anyone is concerned: its row waits for
    /// the queue.
    async fn still_there(&self, id: Uuid) -> Result<bool> {
        let mut conn = self.inner.pool.acquire().await?;
        match place_of(&mut conn, id).await? {
            Some((host, key, _)) => Ok(above(&mut conn, host, &key).await?.0),
            None => Ok(false),
        }
    }

    /// The comment item `id` for a write by `user`: `None` when there is
    /// none, refused when the comment rule denies `operation`.
    async fn comment_to_write(
        &self,
        id: Uuid,
        operation: &str,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        Self::refuse_if_too_deep()?;
        let Some(item) = self.load(id).await?.filter(|i| i.kind == COMMENT_CODE) else {
            return Ok(None);
        };
        if !self.still_there(id).await? {
            return Ok(None);
        }
        if !self.check_access(&item, operation, user).await? {
            return Err(CommentRefused::Denied.into());
        }
        Ok(Some(item))
    }

    /// Check and store a comment's update, and move the counts by what its
    /// status changes. `edited` makes the new fields of the stored ones, or
    /// `None` when they stay: asked for the check, and again of the locked row,
    /// so an edit builds on what another has just stored.
    async fn save_comment(
        &self,
        item: &Item,
        mut input: UpdateItem,
        edited: impl Fn(&Value) -> Option<Value>,
        expected: Option<Uuid>,
        user: &UserContext,
    ) -> Result<Option<CommentItem>> {
        if input
            .status
            .is_some_and(|s| CommentStatus::from_i16(s).is_none())
        {
            return Err(CommentRefused::UnknownStatus.into());
        }
        // A new title is judged with the fields as they are, since the rule
        // names both.
        let retitled = input.title.is_some();
        let fields = |stored: &Value| edited(stored).or_else(|| retitled.then(|| stored.clone()));
        input.fields = fields(&item.fields);
        let title = input.title.clone().unwrap_or_else(|| item.title.clone());
        let (refs, check, _, _) = self
            .checked_file_references(
                &item.item_type,
                input.fields.as_mut(),
                Some(&item.fields),
                Titles {
                    input: &title,
                    stored: Some(&item.title),
                    status: input.status,
                    stored_status: Some(item.status),
                },
                LinkTargets::Now,
            )
            .await?;
        let refs = input.fields.is_some().then_some(&refs);
        if let Some(refs) = refs {
            self.authorize_new_file_references(None, refs, user).await?;
        }

        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a comment's update")?;
        // Before any other lock. An account that is gone is refused by the
        // foreign key of the revision the update writes.
        hold_writer(&mut tx, user).await?;
        if let Some(status) = input.status {
            // Before the comment's own row, in the order every write takes.
            let Some((host, ..)) = place_of(&mut tx, item.id).await? else {
                return Ok(None);
            };
            if hold_host(&mut tx, host).await?.is_none() {
                return Ok(None);
            }
            lock_counts(&mut tx, host).await?;
            // The stored status, now that no other change of it can commit.
            let Some((_, key, stored)) = place_of(&mut tx, item.id).await? else {
                return Ok(None);
            };
            let published = CommentStatus::Published.as_i16();
            if (stored == published) != (status == published) && above(&mut tx, host, &key).await?.1
            {
                let seen = 1 + visible_below(&mut tx, host, &key).await?;
                let moved = if status == published { seen } else { -seen };
                move_counts(&mut tx, host, moved, 0).await?;
            }
        }
        let Some(current) = Item::lock_row(&mut tx, item.id).await? else {
            return Ok(None);
        };
        if current.fields != item.fields {
            input.fields = fields(&current.fields);
        }
        let found = Item::update_in(
            &mut tx,
            item.id,
            user.id,
            input,
            refs,
            None,
            None,
            Some(&check),
            None,
            expected,
        )
        .await?;
        if !found {
            return Ok(None);
        }
        tx.commit()
            .await
            .context("failed to commit a comment's update")?;
        self.invalidate(item.id);

        let Some(saved) = self.comment(item.id).await? else {
            return Ok(None);
        };
        self.comment_written("update", "tap_comment_update", &saved.comment, user)
            .await?;
        Ok(Some(saved))
    }

    /// Delete a comment and every reply under it; `false` when there is no
    /// such comment. Plugins hear of the comment itself, through
    /// `tap_comment_delete`, before it goes.
    ///
    /// Past [`DELETE_AT_ONCE`] rows the comment goes now, which hides its
    /// replies, and the queue deletes them.
    ///
    /// # Errors
    ///
    /// [`CommentRefused::Denied`], or a statement's failure; nothing is
    /// deleted then.
    pub async fn delete_comment(&self, id: Uuid, user: &UserContext) -> Result<bool> {
        if self.comment_to_write(id, "delete", user).await?.is_none() {
            return Ok(false);
        }
        let Some(existing) = self.comment(id).await? else {
            return Ok(false);
        };
        self.dispatch_comment_tap("tap_comment_delete", &existing.comment, user)
            .await?;

        let host = existing.comment.item_id;
        let site = crate::tenant_scope::sql_filter("tenant_id");
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a comment's delete")?;
        if hold_host(&mut tx, host).await?.is_none() {
            return Ok(false);
        }
        lock_counts(&mut tx, host).await?;
        let Some((_, key, status)) = place_of(&mut tx, id).await? else {
            return Ok(false);
        };
        let seen =
            if status == CommentStatus::Published.as_i16() && above(&mut tx, host, &key).await?.1 {
                1 + visible_below(&mut tx, host, &key).await?
            } else {
                0
            };
        // One more than the limit is enough to know it is passed.
        let below: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM (SELECT 1 FROM item WHERE host_id = $1 \
             AND thread > $2 AND thread < $2 || '/'{site} LIMIT $3) below"
        )))
        .bind(host)
        .bind(&key)
        .bind(DELETE_AT_ONCE)
        .fetch_one(&mut *tx)
        .await
        .context("failed to size a comment's replies")?;
        let gone: Vec<Uuid> = if below < DELETE_AT_ONCE {
            sqlx::query_scalar(AssertSqlSafe(format!(
                "DELETE FROM item WHERE host_id = $1 AND kind = 1 \
                 AND thread >= $2 AND thread < $2 || '/'{site} RETURNING id"
            )))
            .bind(host)
            .bind(&key)
            .fetch_all(&mut *tx)
            .await
            .context("failed to delete a comment and its replies")?
        } else {
            sqlx::query(AssertSqlSafe(format!(
                "DELETE FROM item WHERE id = $1{site}"
            )))
            .bind(id)
            .execute(&mut *tx)
            .await
            .context("failed to delete a comment")?;
            crate::host::enqueue_kernel_job(
                &mut *tx,
                QUEUE_PLUGIN,
                QUEUE_NAME,
                &serde_json::to_value(DeleteJob { host, key })?,
                0,
                0,
            )
            .await
            .context("failed to queue the delete of a comment's replies")?;
            vec![id]
        };
        move_counts(&mut tx, host, -seen, -(gone.len() as i64)).await?;
        tx.commit()
            .await
            .context("failed to commit a comment's delete")?;

        for gone in &gone {
            self.inner.cache.invalidate(gone);
        }
        self.invalidate(id);
        self.purge_host(host);
        info!(comment_id = %id, deleted = gone.len(), "comment deleted");
        self.audit_comment("delete", id, host, user).await;
        Ok(true)
    }

    /// Run one [`DeleteJob`]: a few batches, and the next job when more is
    /// left, so no job outlives its claim. Running one again is harmless.
    pub(crate) async fn run_comment_delete(&self, job: &DeleteJob) -> Result<()> {
        for _ in 0..BATCHES_PER_JOB {
            if self.delete_comment_batch(job).await? == 0 {
                return Ok(());
            }
        }
        crate::host::enqueue_kernel_job(
            &self.inner.pool,
            QUEUE_PLUGIN,
            QUEUE_NAME,
            &serde_json::to_value(job)?,
            0,
            0,
        )
        .await
        .context("failed to queue the rest of a comment's delete")?;
        Ok(())
    }

    /// Delete a batch of what a [`DeleteJob`] names, in a transaction of its
    /// own; how many went, zero when nothing is left. A comment that stands
    /// at the job's key is a later one, and so is what is under it: the job
    /// ran before, and there is nothing left of it.
    async fn delete_comment_batch(&self, job: &DeleteJob) -> Result<usize> {
        let site = crate::tenant_scope::sql_filter("tenant_id");
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a batch of a comment's delete")?;
        // A deleted host took its comments with it.
        if hold_host(&mut tx, job.host).await?.is_none() {
            return Ok(0);
        }
        lock_counts(&mut tx, job.host).await?;
        let gone: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
            "DELETE FROM item WHERE id IN ( \
                 SELECT id FROM item WHERE host_id = $1 AND kind = 1 \
                 AND thread > $2 AND thread < $2 || '/'{site} ORDER BY thread LIMIT $3) \
             AND NOT EXISTS (SELECT 1 FROM item WHERE host_id = $1 AND thread = $2) \
             RETURNING id"
        )))
        .bind(job.host)
        .bind(&job.key)
        .bind(DELETE_BATCH)
        .fetch_all(&mut *tx)
        .await
        .context("failed to delete a batch of replies")?;
        move_counts(&mut tx, job.host, 0, -(gone.len() as i64)).await?;
        tx.commit()
            .await
            .context("failed to commit a batch of a comment's delete")?;
        for gone in &gone {
            self.inner.cache.invalidate(gone);
        }
        if let Some(any) = gone.first() {
            // Tells every other server too.
            self.invalidate(*any);
        }
        Ok(gone.len())
    }

    /// A page of `host`'s thread as `user` sees it ([`read_thread`]): empty
    /// when they may not view the host, or its comments are hidden.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn comment_thread(
        &self,
        host: Uuid,
        order: ThreadOrder,
        after: Option<&ThreadCursor>,
        limit: usize,
        user: &UserContext,
    ) -> Result<ThreadPage> {
        let Some(host) = self.load(host).await? else {
            return Ok(ThreadPage::default());
        };
        if !self.check_access(&host, "view", user).await?
            || self.comment_mode(&host).await? == CommentMode::Hidden
        {
            return Ok(ThreadPage::default());
        }
        read_thread(&self.inner.pool, host.id, order, after, limit).await
    }

    /// What the comment rule reads of comment `item` beyond the item itself:
    /// to view, whether `user` may view its host; for anything else, the
    /// plugins' `tap_comment_access` answers.
    pub(super) async fn comment_access_facts(
        &self,
        item: &Item,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
    ) -> Result<()> {
        let host: Option<Uuid> = sqlx::query_scalar("SELECT host_id FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_optional(&self.inner.pool)
            .await
            .context("failed to read a comment's host")?
            .flatten();
        if facts.operation == "view" {
            let host = match host {
                Some(host) => self.load(host).await?,
                None => None,
            };
            // A comment on a comment is none: a host is never decided here.
            if let Some(host) = host.filter(|h| h.kind != COMMENT_CODE) {
                facts.item.host_viewable = Box::pin(self.check_access(&host, "view", user)).await?
                    && self.still_there(item.id).await?;
            }
            return Ok(());
        }
        // An item save is the edit a plugin knows.
        let operation = match facts.operation.as_str() {
            "update" => "edit",
            other => other,
        };
        let input = json!({
            "comment_id": item.id,
            "item_id": host,
            "author_id": item.author_id,
            "operation": operation,
            "user_id": user.id,
        })
        .to_string();
        let answers = self
            .inner
            .dispatcher
            .dispatch("tap_comment_access", &input, self.tap_state(user))
            .await;
        facts.plugins = answers
            .iter()
            .map(|a| crate::services::comment::plugin_verdict(&a.plugin_name, &a.output))
            // A credential narrower than the account is opened nothing by a
            // plugin; a Deny still holds.
            .filter(|v| {
                !user.is_scope_limited() || *v != crate::access::PluginVerdict::Grant
            })
            .collect();
        Ok(())
    }

    /// Send a comment to one of the comment taps, as a comment of the
    /// `comment` table is sent.
    async fn dispatch_comment_tap(
        &self,
        tap: &str,
        comment: &Comment,
        user: &UserContext,
    ) -> Result<()> {
        let json = serde_json::to_string(comment).context("serialize comment")?;
        self.dispatch_write_tap(tap, &json, user).await;
        Ok(())
    }

    /// What follows a committed write: the host's pages are out of date, the
    /// plugins hear of it, and it is audited.
    async fn comment_written(
        &self,
        action: &str,
        tap: &str,
        comment: &Comment,
        user: &UserContext,
    ) -> Result<()> {
        self.purge_host(comment.item_id);
        self.dispatch_comment_tap(tap, comment, user).await?;
        info!(comment_id = %comment.id, item_id = %comment.item_id, action, "comment written");
        self.audit_comment(action, comment.id, comment.item_id, user)
            .await;
        Ok(())
    }

    /// Purge the pages of the item a comment is on.
    fn purge_host(&self, host: Uuid) {
        crate::edge_cache::purge([
            crate::edge_cache::tags::item_tag(host),
            crate::edge_cache::tags::ITEMS.to_string(),
        ]);
    }

    /// Audit a comment write under the names the comment routes' are.
    async fn audit_comment(&self, action: &str, id: Uuid, host: Uuid, user: &UserContext) {
        if let Some(audit) = self.inner.audit.get() {
            audit
                .record(
                    action,
                    "comment",
                    id,
                    user.authenticated.then_some(user.id),
                    json!({ "item_id": host }),
                )
                .await;
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn segments_sort_as_their_numbers() {
        assert_eq!(segment(1), "11");
        assert_eq!(segment(35), "1z");
        assert_eq!(segment(36), "210");
        assert_eq!(segment(MAX_NUMBER), "9zzzzzzzzz");
        let all: Vec<String> = (0..50_000).map(segment).collect();
        assert!(all.is_sorted(), "{all:?}");
        for n in [0, 1, 35, 36, 1_295, 1_296, MAX_NUMBER] {
            assert_eq!(number(&segment(n)), Some(n));
        }
        assert_eq!(number(""), None);
    }

    #[test]
    fn a_key_follows_the_last_of_its_level() {
        let next = |parent, greatest| next_key(parent, greatest).unwrap();
        assert_eq!(next(None, None), "11");
        assert_eq!(next(None, Some("1a.10.12")), "1b");
        assert_eq!(next(None, Some("1z")), "210");
        assert_eq!(next(Some("1a"), None), "1a.11");
        assert_eq!(next(Some("1a"), Some("1a.1z.11")), "1a.210");
        assert!(next_key(None, Some("not a key")).is_err());
        let deep = vec!["11"; 700].join(".");
        let refused = next_key(Some(&deep), None).unwrap_err();
        assert_eq!(
            refused.downcast_ref::<CommentRefused>(),
            Some(&CommentRefused::TooDeep)
        );
    }

    #[test]
    fn a_comment_is_seen_when_all_above_it_is() {
        let count = |mut visible: Visible, rows: &[(&str, i16)]| {
            for (key, status) in rows {
                visible.add(key.to_string(), *status);
            }
            visible.count
        };
        let thread = [
            ("11", 1),
            ("11.11", 2),
            ("11.11.11", 1),
            ("11.12", 1),
            ("11.12.11", 1),
            // Its parent is gone.
            ("12.11", 1),
            ("13", 3),
            ("13.11", 1),
            ("14", 1),
        ];
        assert_eq!(count(Visible::default(), &thread), 4);
        assert_eq!(count(Visible::under("11"), &thread[1..5]), 2);
    }

    #[test]
    fn the_comments_above_one_are_its_prefixes() {
        assert_eq!(ancestors("1a").count(), 0);
        assert_eq!(ancestors("1a.10.2zz").collect::<Vec<_>>(), ["1a", "1a.10"]);
    }
}
