//! Comments as items (BG11 part 8): what [`ItemService`] does with an item of
//! kind `comment`.
//!
//! A comment item is on another item, its host (`item.host_id`), at a place in
//! the host's thread (`item.thread`). Its title is the subject, its `body`
//! field the text, its `parent` field the comment it answers. The comment
//! routes, the JSON API, the moderation screens and a plugin's `save-item` all
//! write them here; an import writes the row itself, and has its place chosen
//! here ([`place_import`]). `comment`, the name of the table that held comments
//! until 0.108.0, is a view of the same columns that refuses every write.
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
//! (`hold_writer`) and before any comment's own row. With the row of a comment the
//! database holds its type too (`comment_type_held`), which a change of the type waits
//! for, before it touches a row (`ItemType::wait_for_comments`). The erasure of an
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

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use tracing::{debug, info};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::comment_fields;
use super::comment_settings::{CommentMode, CommentSettings, MAX_PER_PAGE, effective_mode};
use super::item_checks::{LinkTargets, Titles, without};
use super::item_service::{FieldAccessItem, ItemService};
use super::kind::{COMMENT_CODE, COMMENT_KIND, stands_alone};
use crate::aggregate::{self, ALL, COMMENTS, Delta, PUBLIC};
use crate::display::link_targets::drop_unsent;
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

/// The longest thread key the move of the comments of before 0.108.0 gives, to
/// a thread deeper than a new reply may make one. Its cursors are read too.
const MAX_MOVED_KEY: usize = 2_600;

/// How many times a page reads on past hidden comments before it is returned
/// short, with a cursor to go on from.
const MAX_ROUNDS: usize = 10;

/// The reserved queue owner of the deletes a request leaves behind.
pub const QUEUE_PLUGIN: &str = crate::plugin::names::KERNEL_COMMENT_DELETE;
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

/// The mail a comment write queues in its own transaction, so the notice
/// commits or rolls back with the comment.
pub struct CommentNotice<'a> {
    /// The service that queues it.
    pub email: &'a crate::services::email::EmailService,
    /// The mail for the comment as it was (`None` for a new one) and as it is;
    /// `None` when there is none to send.
    #[allow(clippy::type_complexity)] // One closure, named by its field.
    pub build: Box<
        dyn FnOnce(Option<&Comment>, &Comment) -> Option<crate::services::email::NewMail>
            + Send
            + 'a,
    >,
}

/// What the values of a comment form are judged as.
#[derive(Debug, Clone, Copy)]
pub enum JudgedAs<'a> {
    /// A new comment of this type.
    New(&'a str),
    /// An edit of this comment, by a form that showed these links.
    Edit(Uuid, &'a Map<String, Value>),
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
    /// The comment type it is of.
    #[serde(skip)]
    pub item_type: String,
    /// The fields its type adds ([`comment_fields`]), as stored: no field
    /// access is decided. Absent when it holds none.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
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
    /// A value for something that is no field its type adds to a comment.
    UnknownField,
    /// A text in a format the writer may not use.
    Format,
    /// The type the host's comments are of is not there, or is no comment
    /// type: this site named a type of its own `comment`.
    NoCommentType,
    /// A plugin that guards fields is missing or fails: a field a new comment must
    /// fill in is hidden, or nobody can say who is shown a value.
    Unavailable,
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
            Self::UnknownField => "A comment has no such field",
            Self::Format => "You may not use that text format",
            Self::NoCommentType => "This site has no comment type",
            Self::Unavailable => "Comments cannot be taken at the moment",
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

impl ThreadCursor {
    /// The cursor as an address carries it (`?after=`): a key, a root and a key
    /// joined by `~` where the key alone does not say the root, or a date and
    /// an id joined by `-`.
    pub fn to_param(&self) -> String {
        match self {
            Self::Key(key) => key.clone(),
            Self::Root { root, last } if root_of(last) == root => last.clone(),
            Self::Root { root, last } => format!("{root}~{last}"),
            Self::Date { created, id } => format!("{created}-{}", id.simple()),
        }
    }

    /// Read [`Self::to_param`] for a thread in `order`; `None` for anything
    /// it does not write, which is read as the start of the thread.
    pub fn from_param(order: ThreadOrder, text: &str) -> Option<Self> {
        let key = |text: &str| {
            let plain =
                |b: u8| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'.' || b == b'/';
            (!text.is_empty() && text.len() <= MAX_MOVED_KEY + 1 && text.bytes().all(plain))
                .then(|| text.to_string())
        };
        match order {
            ThreadOrder::OldestFirst => key(text).map(Self::Key),
            ThreadOrder::NewestFirst => {
                let (root, last) = text.split_once('~').unwrap_or((root_of(text), text));
                Some(Self::Root {
                    root: key(root)?,
                    last: key(last)?,
                })
            }
            ThreadOrder::Flat { .. } => {
                let (created, id) = text.rsplit_once('-')?;
                Some(Self::Date {
                    created: created.parse().ok()?,
                    id: Uuid::try_parse(id).ok()?,
                })
            }
        }
    }
}

/// The top level comment's key in `key`, which may end past one (`1a/`).
fn root_of(key: &str) -> &str {
    key.split(['.', '/']).next().unwrap_or_default()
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
    /// How many comments of the whole thread a visitor sees, read in the
    /// page's own statement. `None` when that read no comment.
    pub total: Option<i64>,
}

/// A comment's row, as the reads select it ([`COLUMNS`]).
#[derive(sqlx::FromRow)]
pub(crate) struct Row {
    id: Uuid,
    host_id: Uuid,
    item_type: String,
    author_id: Uuid,
    title: String,
    fields: Value,
    status: i16,
    created: i64,
    changed: i64,
    thread: String,
    /// [`ThreadPage::total`], where the statement reads it ([`thread_sql`]).
    #[sqlx(default)]
    total: Option<i64>,
}

/// The columns of [`Row`], of the row named `r`.
pub(crate) const COLUMNS: &str = "r.id, r.host_id, r.type AS item_type, r.author_id, r.title, r.fields, \
     r.status, r.created, r.changed, r.thread";

/// A comment item is read as its comment.
impl std::ops::Deref for CommentItem {
    type Target = Comment;

    fn deref(&self) -> &Comment {
        &self.comment
    }
}

impl CommentItem {
    /// A comment of `item_type` with `fields` that is stored nowhere: what a
    /// preview draws.
    pub(crate) fn preview(item_type: String, fields: CommentFields) -> Self {
        let mut fields = fields.unwrap_or_default();
        fields.retain(|_, value| !value.is_null());
        Self {
            comment: Comment {
                id: Uuid::now_v7(),
                item_id: Uuid::nil(),
                parent_id: None,
                author_id: Uuid::nil(),
                subject: None,
                body: String::new(),
                body_format: DEFAULT_FORMAT.to_string(),
                status: CommentStatus::Published.as_i16(),
                created: 0,
                changed: 0,
                tombstone: false,
                depth: 0,
            },
            thread: String::new(),
            item_type,
            fields,
        }
    }

    /// The JSON the comment taps are sent: the comment, `fields`, what it holds in
    /// those its type adds, when it holds any, and `public`, what everybody is
    /// shown of them, under `public_fields` when the type adds any.
    fn payload(
        &self,
        fields: &Map<String, Value>,
        public: Option<Map<String, Value>>,
    ) -> serde_json::Result<String> {
        #[derive(Serialize)]
        struct Payload<'a> {
            #[serde(flatten)]
            comment: &'a Comment,
            #[serde(skip_serializing_if = "Map::is_empty")]
            fields: &'a Map<String, Value>,
            #[serde(skip_serializing_if = "Option::is_none")]
            public_fields: Option<Map<String, Value>>,
        }
        serde_json::to_string(&Payload {
            comment: &self.comment,
            fields,
            public_fields: public,
        })
    }
}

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
            item_type: row.item_type,
            fields: comment_fields::extras_of(&row.fields),
        }
    }
}

/// A new comment's title and fields, checked by the rules of its type.
struct CheckedComment {
    item_type: String,
    title: String,
    fields: Value,
    refs: super::file_refs::FileReferences,
}

/// Values for the fields a comment type adds, by name, a null taking one away;
/// `None` says nothing of any.
pub type CommentFields = Option<Map<String, Value>>;

/// Put `extra` over `fields`, a comment's.
fn put_fields(fields: &mut Value, extra: Option<&Map<String, Value>>) {
    let Some(fields) = fields.as_object_mut() else {
        return;
    };
    for (name, value) in extra.into_iter().flatten() {
        if value.is_null() {
            fields.remove(name);
        } else {
            fields.insert(name.clone(), value.clone());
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
pub(crate) struct Visible {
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

    /// Count the next comment; whether a visitor sees it.
    pub(crate) fn add(&mut self, key: String, status: i16) -> bool {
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
        let seen = seen && status == CommentStatus::Published.as_i16();
        if seen {
            self.count += 1;
            self.above.push(key);
        }
        seen
    }
}

// ---------------------------------------------------------------------------
// Under the lock
// ---------------------------------------------------------------------------

/// Hold the row of the account that writes, before anything else: the rows a
/// comment write adds refer to it, and an erasure of the account holds it
/// while it waits for the counts this write is about to lock. `false` when
/// there is no such account.
async fn hold_writer(conn: &mut PgConnection, account: Uuid) -> Result<bool> {
    let held: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
        .bind(account)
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
/// `None` when the site has no such item, or it is one nobody comments on (a
/// comment, a menu link). It may be on any stage: one moved
/// off Live keeps its comments.
async fn hold_host(conn: &mut PgConnection, host: Uuid) -> Result<Option<Held>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT stage_id, tenant_id FROM item WHERE id = $1 AND {}{} FOR KEY SHARE",
        super::kind::standalone_predicate(),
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

/// Take the two locks of a write to a comment on `host`, for an import that
/// locks the comment's row before it changes it.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn hold_thread(conn: &mut PgConnection, host: Uuid) -> Result<()> {
    if hold_host(conn, host).await?.is_some() {
        lock_counts(conn, host).await?;
    }
    Ok(())
}

/// The comment item `id`, read on `executor`; `None` for anything else.
async fn comment_in<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
    id: Uuid,
) -> Result<Option<CommentItem>> {
    let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM item r WHERE r.id = $1 AND r.kind = 1 \
         AND r.host_id IS NOT NULL AND r.thread IS NOT NULL{}",
        crate::tenant_scope::sql_filter("r.tenant_id")
    )))
    .bind(id)
    .fetch_optional(executor)
    .await
    .context("failed to read a comment")?;
    Ok(row.map(Into::into))
}

/// Queue the mail of a write in its transaction; the service to wake once it
/// commits.
async fn queue_notice<'a>(
    conn: &mut PgConnection,
    notice: Option<CommentNotice<'a>>,
    before: Option<&Comment>,
    after: &Comment,
) -> Result<Option<&'a crate::services::email::EmailService>> {
    let Some(CommentNotice { email, build }) = notice else {
        return Ok(None);
    };
    let Some(mail) = build(before, after) else {
        return Ok(None);
    };
    email.queue(&mut *conn, mail).await?;
    Ok(Some(email))
}

/// A visitor who is not signed in, and which fields of a comment they may see.
struct PublicView {
    visitor: UserContext,
    may: std::collections::HashMap<String, bool>,
}

/// Those of `added` a plugin is told the public value of: not a reference to an item or
/// a tag, which holds nothing but an id.
fn told_to_plugins<'a>(
    added: impl IntoIterator<Item = &'a FieldDefinition>,
) -> impl Iterator<Item = &'a FieldDefinition> {
    added.into_iter().filter(|field| {
        !matches!(
            field.field_type,
            FieldType::RecordReference(_) | FieldType::CategoryReference(_)
        )
    })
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

/// The key of a new comment on `host` answering `parent`, and whether every
/// comment above it is published. Under the host's count's lock.
async fn allocate(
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

/// Lock the host's count and move it by what comment `id` taking `status`
/// changes, before the caller stores the status; `false` when the comment or
/// its host is gone.
async fn count_status(conn: &mut PgConnection, id: Uuid, status: i16) -> Result<bool> {
    let Some((host, ..)) = place_of(conn, id).await? else {
        return Ok(false);
    };
    if hold_host(conn, host).await?.is_none() {
        return Ok(false);
    }
    lock_counts(conn, host).await?;
    // The stored status, now that no other change of it can commit.
    let Some((_, key, stored)) = place_of(conn, id).await? else {
        return Ok(false);
    };
    let published = CommentStatus::Published.as_i16();
    if (stored == published) != (status == published) && above(conn, host, &key).await?.1 {
        let seen = 1 + visible_below(conn, host, &key).await?;
        let moved = if status == published { seen } else { -seen };
        move_counts(conn, host, moved, 0).await?;
    }
    Ok(true)
}

/// Delete comment `id` of `host` and every reply under it, and move the
/// counts: the comments deleted, or `None` when it or its host is gone. Past
/// [`DELETE_AT_ONCE`] rows only the comment goes now, which hides its replies,
/// and the queue deletes them.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn remove_in(
    conn: &mut PgConnection,
    host: Uuid,
    id: Uuid,
) -> Result<Option<Vec<Uuid>>> {
    let site = crate::tenant_scope::sql_filter("tenant_id");
    if hold_host(conn, host).await?.is_none() {
        return Ok(None);
    }
    lock_counts(conn, host).await?;
    let Some((_, key, status)) = place_of(conn, id).await? else {
        return Ok(None);
    };
    let seen = if status == CommentStatus::Published.as_i16() && above(conn, host, &key).await?.1 {
        1 + visible_below(conn, host, &key).await?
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
    .fetch_one(&mut *conn)
    .await
    .context("failed to size a comment's replies")?;
    let gone: Vec<Uuid> = if below < DELETE_AT_ONCE {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "DELETE FROM item WHERE host_id = $1 AND kind = 1 \
             AND thread >= $2 AND thread < $2 || '/'{site} RETURNING id"
        )))
        .bind(host)
        .bind(&key)
        .fetch_all(&mut *conn)
        .await
        .context("failed to delete a comment and its replies")?
    } else {
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM item WHERE id = $1{site}"
        )))
        .bind(id)
        .execute(&mut *conn)
        .await
        .context("failed to delete a comment")?;
        crate::host::enqueue_kernel_job(
            &mut *conn,
            QUEUE_PLUGIN,
            QUEUE_NAME,
            &serde_json::to_value(DeleteJob {
                v: crate::batch::JOB_FORMAT,
                host,
                key,
            })?,
            0,
            0,
        )
        .await
        .context("failed to queue the delete of a comment's replies")?;
        vec![id]
    };
    let count = i64::try_from(gone.len()).unwrap_or(i64::MAX);
    move_counts(conn, host, -seen, -count).await?;
    Ok(Some(gone))
}

// ---------------------------------------------------------------------------
// Imports
// ---------------------------------------------------------------------------

/// A comment as an import file describes it, checked.
pub struct ImportedComment<'a> {
    pub id: Uuid,
    pub host_id: Uuid,
    /// Its type; one that is stored keeps its own.
    pub item_type: &'a str,
    pub parent_id: Option<Uuid>,
    pub author_id: Uuid,
    pub title: &'a str,
    pub fields: &'a Value,
    pub status: i16,
    pub created: i64,
    pub changed: i64,
}

/// Store a new comment of an import in its transaction, with the file's id
/// and dates: placed at the end of the comments it stands among, and counted.
/// Whether the comment before it there is a later one, so that the host's
/// thread has to be put in order ([`order_thread`]) before the import commits.
///
/// # Errors
///
/// [`CommentRefused`], or a statement's failure.
pub async fn place_import(conn: &mut PgConnection, comment: &ImportedComment<'_>) -> Result<bool> {
    let host = comment.host_id;
    if hold_host(conn, host).await?.is_none() {
        return Err(CommentRefused::HostNotFound.into());
    }
    move_counts(conn, host, 0, 1).await?;
    let (key, seen) = allocate(conn, host, comment.parent_id).await?;
    let own = key.rsplit_once('.').map_or(key.as_str(), |(_, own)| own);
    let before = number(own).unwrap_or(1) - 1;
    let late = before > 0 && {
        let sibling = match key.rsplit_once('.') {
            Some((above, _)) => format!("{above}.{}", segment(before)),
            None => segment(before),
        };
        let earlier: Option<bool> = sqlx::query_scalar(
            "SELECT (created, id) < ($3, $4) FROM item \
             WHERE host_id = $1 AND thread = $2 AND kind = 1",
        )
        .bind(host)
        .bind(&sibling)
        .bind(comment.created)
        .bind(comment.id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to read the comment before an imported one")?;
        earlier != Some(true)
    };
    sqlx::query(
        "INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
         changed, promote, sticky, fields, stage_id, language, item_group_id, tenant_id, \
         host_id, thread) \
         SELECT $1, NULL, $2, $3, $4, $5, $6, $7, 0, 0, $8, $9, h.language, $1, h.tenant_id, \
         h.id, $11 FROM item h WHERE h.id = $10",
    )
    .bind(comment.id)
    .bind(comment.item_type)
    .bind(comment.title)
    .bind(comment.author_id)
    .bind(comment.status)
    .bind(comment.created)
    .bind(comment.changed)
    .bind(comment.fields)
    .bind(LIVE_STAGE_ID)
    .bind(host)
    .bind(&key)
    .execute(&mut *conn)
    .await
    .context("failed to insert the comment")?;
    import_revision(conn, comment, Some("Initial revision")).await?;
    if seen && comment.status == CommentStatus::Published.as_i16() {
        move_counts(conn, host, 1, 0).await?;
    }
    Ok(late)
}

/// Store an import's change of a stored comment, which stays where it is.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn change_import(
    conn: &mut PgConnection,
    comment: &ImportedComment<'_>,
) -> Result<()> {
    if !count_status(conn, comment.id, comment.status).await? {
        return Err(CommentRefused::HostNotFound.into());
    }
    sqlx::query(
        "UPDATE item SET author_id = $2, title = $3, fields = $4, status = $5, created = $6, \
         changed = $7 WHERE id = $1 AND kind = 1",
    )
    .bind(comment.id)
    .bind(comment.author_id)
    .bind(comment.title)
    .bind(comment.fields)
    .bind(comment.status)
    .bind(comment.created)
    .bind(comment.changed)
    .execute(&mut *conn)
    .await
    .context("failed to update the comment")?;
    import_revision(conn, comment, None).await
}

/// The revision of an imported comment, made its current one.
async fn import_revision(
    conn: &mut PgConnection,
    comment: &ImportedComment<'_>,
    log: Option<&str>,
) -> Result<()> {
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
         tenant_id) SELECT $1, i.id, i.author_id, i.title, i.status, i.fields, i.changed, $3, \
         i.tenant_id FROM item i WHERE i.id = $2",
    )
    .bind(revision)
    .bind(comment.id)
    .bind(log)
    .execute(&mut *conn)
    .await
    .context("failed to insert the comment's revision")?;
    sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
        .bind(revision)
        .bind(comment.id)
        .execute(conn)
        .await
        .context("failed to point the comment at its revision")?;
    Ok(())
}

/// Give the comments of `host` new keys in the order of their dates, for an
/// import that wrote one before a comment already there. Replies left under a
/// deleted comment, which nobody sees and the queue was to delete, go here.
///
/// # Errors
///
/// A statement's failure.
pub async fn order_thread(conn: &mut PgConnection, host: Uuid) -> Result<()> {
    if hold_host(conn, host).await?.is_none() {
        return Ok(());
    }
    lock_counts(conn, host).await?;
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, thread FROM item WHERE host_id = $1 AND kind = 1 AND thread IS NOT NULL \
         ORDER BY created, id",
    )
    .bind(host)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read a thread to order")?;
    let mut below: std::collections::HashMap<&str, Vec<(Uuid, &str)>> = Default::default();
    for (id, key) in &rows {
        let above = key.rsplit_once('.').map_or("", |(above, _)| above);
        below.entry(above).or_default().push((*id, key));
    }
    let (mut ids, mut keys) = (Vec::new(), Vec::new());
    let mut placed = 0;
    let mut waiting = vec![(String::new(), String::new())];
    while let Some((old, new)) = waiting.pop() {
        for (at, (id, key)) in below
            .remove(old.as_str())
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let own = segment(at as u64 + 1);
            let given = if new.is_empty() {
                own
            } else {
                format!("{new}.{own}")
            };
            placed += 1;
            if given != key {
                ids.push(id);
                keys.push(given.clone());
            }
            waiting.push((key.to_string(), given));
        }
    }
    let orphans: Vec<Uuid> = below.into_values().flatten().map(|(id, _)| id).collect();
    debug_assert_eq!(placed + orphans.len(), rows.len());
    if !orphans.is_empty() {
        sqlx::query("DELETE FROM item WHERE id = ANY($1) AND kind = 1")
            .bind(&orphans)
            .execute(&mut *conn)
            .await
            .context("failed to delete the replies to a deleted comment")?;
        let count = i64::try_from(orphans.len()).unwrap_or(i64::MAX);
        move_counts(conn, host, 0, -count).await?;
    }
    sqlx::query(
        "UPDATE item SET thread = o.thread FROM unnest($1::uuid[], $2::text[]) AS o(id, thread) \
         WHERE item.id = o.id",
    )
    .bind(&ids)
    .bind(&keys)
    .execute(conn)
    .await
    .context("failed to order a thread")?;
    Ok(())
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

/// When the item row named `item` was last active: the later of its own change
/// and the newest comment a visitor of it sees (published, with every comment
/// above it there and published). An expression for the select list, a condition
/// or the order of a statement over items. `item` is an identifier of the
/// caller's own, quoted where it has to be.
///
/// It reads an item's comments newest first by `idx_item_comment_flat` and stops
/// at the first a visitor sees; a reply's parents are a range of
/// `idx_item_comment_thread`.
pub fn last_activity_sql(item: &str) -> String {
    // `item` may be what a gather calls a table it joins: letters, digits and
    // underscores, so it is never the name of the comment read for it.
    let c = "\"the comment\"";
    format!(
        "GREATEST({item}.changed, COALESCE((SELECT {c}.created FROM item {c} \
         WHERE {c}.host_id = {item}.id AND {c}.kind = {COMMENT_CODE} AND {c}.status = {published} \
         AND (strpos({c}.thread, '.') = 0 OR \
         (SELECT count(*) FROM item _a WHERE _a.host_id = {c}.host_id AND _a.kind = {COMMENT_CODE} \
         AND _a.status = {published} AND _a.thread >= split_part({c}.thread, '.', 1) \
         AND _a.thread < {c}.thread AND starts_with({c}.thread, _a.thread || '.')) \
         = length({c}.thread) - length(replace({c}.thread, '.', ''))) \
         ORDER BY {c}.created DESC, {c}.id DESC LIMIT 1), 0))",
        published = CommentStatus::Published.as_i16()
    )
}

/// The statement of one page's read, on the request's site.
///
/// Its parameters are the host (`$1`), the cursor's values in the order
/// [`ThreadCursor`] declares them, and how many rows to read. Each reads that
/// many rows of one range of a partial index: `idx_item_comment_thread`, or
/// `idx_item_comment_flat`. The newest first read goes from one top level
/// comment to the next by `idx_item_comment_roots`, one key each, and reads
/// what is under each up to what the page still wants.
///
/// With them it reads how many comments a visitor of the host sees, once, by
/// the primary key of the aggregate store.
pub fn thread_sql(order: ThreadOrder) -> String {
    let total = format!(
        "{COLUMNS}, COALESCE((SELECT n.value FROM item_aggregate n WHERE n.name = '{COMMENTS}' \
         AND n.key = $1::uuid::text AND n.scope = '{PUBLIC}'), 0) AS total"
    );
    thread_sql_of(order, &total)
}

/// [`thread_sql`], selecting `columns` of the row named `r`. It reads the
/// published comments alone, so a thread with thousands held back sends none of
/// them; a published reply under one that is not is found by its key
/// ([`read_visible`]).
fn thread_sql_of(order: ThreadOrder, columns: &str) -> String {
    let site = format!(
        "{} AND r.status = {}",
        crate::tenant_scope::sql_filter("r.tenant_id"),
        CommentStatus::Published.as_i16()
    );
    match order {
        ThreadOrder::OldestFirst => format!(
            "SELECT {columns} FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
             AND r.thread > $2::text{site} ORDER BY r.thread LIMIT $3"
        ),
        ThreadOrder::Flat { newest_first } => {
            let (past, by) = if newest_first {
                ("<", "DESC")
            } else {
                (">", "ASC")
            };
            format!(
                "SELECT {columns} FROM item r WHERE r.host_id = $1 AND r.kind = 1 \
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
             SELECT {columns} FROM walk w \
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
    read_visible(pool, host, &thread_sql(order), order, after, limit).await
}

/// How many keys a walk to a page reads at once.
const KEYS_AT_ONCE: usize = 1_000;

/// The columns of [`Row`] a walk reads: where a comment is and whether it is
/// seen, without its words.
const PLACES: &str = "r.id, r.host_id, r.type AS item_type, r.author_id, ''::text AS title, '{}'::jsonb AS fields, \
     r.status, r.created, r.changed, r.thread";

/// Where the page after the first `skip` comments of the thread starts, for a
/// request that names a page by its number. `None` when the thread ends
/// before it, and for `skip` 0. It walks the keys before the page, a thousand
/// at a time, and reads no comment.
///
/// # Errors
///
/// A statement's failure.
pub async fn page_start(
    pool: &PgPool,
    host: Uuid,
    order: ThreadOrder,
    skip: usize,
) -> Result<Option<ThreadCursor>> {
    let sql = thread_sql_of(order, PLACES);
    let mut left = skip;
    let mut after = None;
    while left > 0 {
        let limit = left.min(KEYS_AT_ONCE);
        let step = read_visible(pool, host, &sql, order, after.as_ref(), limit).await?;
        left -= step.comments.len();
        let Some(next) = step.next else {
            return Ok(None);
        };
        after = Some(next);
    }
    Ok(after)
}

/// Where a comment is read: the page that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentPage {
    /// The page's number, from 1; `None` past the pages looked at.
    pub number: Option<usize>,
    /// Where it starts; `None` at the start of the thread.
    pub start: Option<ThreadCursor>,
}

/// The page of `per_page` comments that comment `id` of `host` is on, looked
/// for on the first `pages` pages; past them, a page that starts at the
/// comment. `None` when no visitor sees it, or it is not there.
///
/// # Errors
///
/// A statement's failure.
pub async fn page_of_comment(
    pool: &PgPool,
    host: Uuid,
    order: ThreadOrder,
    per_page: usize,
    id: Uuid,
    pages: usize,
) -> Result<Option<CommentPage>> {
    let sql = thread_sql_of(order, PLACES);
    let per_page = per_page.max(1);
    let Some(comment) = comment_in(pool, id).await? else {
        return Ok(None);
    };
    if comment.comment.item_id != host
        || !comment
            .comment
            .status()
            .is_some_and(CommentStatus::is_visible)
    {
        return Ok(None);
    }
    {
        let mut conn = pool.acquire().await?;
        if !above(&mut conn, host, &comment.thread).await?.1 {
            return Ok(None);
        }
    }
    let mut after = None;
    let mut start = None;
    let mut seen = 0;
    'pages: while seen < pages.saturating_mul(per_page) {
        let step = read_visible(pool, host, &sql, order, after.as_ref(), KEYS_AT_ONCE).await?;
        for place in &step.comments {
            if place.comment.id == id {
                return Ok(Some(CommentPage {
                    number: Some(seen / per_page + 1),
                    start,
                }));
            }
            seen += 1;
            if seen.is_multiple_of(per_page) {
                if seen / per_page >= pages {
                    break 'pages;
                }
                start = Some(cursor_after(order, place));
            }
        }
        match step.next {
            Some(next) => after = Some(next),
            // Written or hidden since it was read above.
            None => return Ok(None),
        }
    }
    Ok(Some(CommentPage {
        number: None,
        start: Some(cursor_before(order, &comment)),
    }))
}

/// The cursor whose page starts after `comment`.
fn cursor_after(order: ThreadOrder, comment: &CommentItem) -> ThreadCursor {
    match order {
        ThreadOrder::OldestFirst => ThreadCursor::Key(comment.thread.clone()),
        ThreadOrder::NewestFirst => ThreadCursor::Root {
            root: root_of(&comment.thread).to_string(),
            last: comment.thread.clone(),
        },
        ThreadOrder::Flat { .. } => ThreadCursor::Date {
            created: comment.comment.created,
            id: comment.comment.id,
        },
    }
}

/// The cursor whose page starts with `comment`.
fn cursor_before(order: ThreadOrder, comment: &CommentItem) -> ThreadCursor {
    // Past everything under the sibling before it, there or not.
    let before = || match comment.thread.rsplit_once('.') {
        Some((above, own)) => format!(
            "{above}.{}/",
            segment(number(own).unwrap_or(0).saturating_sub(1))
        ),
        None => format!(
            "{}/",
            segment(number(&comment.thread).unwrap_or(0).saturating_sub(1))
        ),
    };
    let id = comment.comment.id.as_u128();
    match order {
        ThreadOrder::OldestFirst => ThreadCursor::Key(before()),
        ThreadOrder::NewestFirst => ThreadCursor::Root {
            root: root_of(&comment.thread).to_string(),
            last: before(),
        },
        ThreadOrder::Flat { newest_first } => ThreadCursor::Date {
            created: comment.comment.created,
            id: Uuid::from_u128(if newest_first {
                id.saturating_add(1)
            } else {
                id.saturating_sub(1)
            }),
        },
    }
}

/// [`read_thread`] of any `limit`, by `sql`, a statement of [`thread_sql_of`].
async fn read_visible(
    pool: &PgPool,
    host: Uuid,
    sql: &str,
    order: ThreadOrder,
    after: Option<&ThreadCursor>,
    limit: usize,
) -> Result<ThreadPage> {
    let published = CommentStatus::Published.as_i16();
    let mut cursor = start_of(order, after);
    let mut page = ThreadPage::default();
    // Each round past hidden comments reads twice as many as the one before,
    // so a run of a few thousand is a few statements.
    let mut asked = limit;
    for _ in 0..MAX_ROUNDS {
        let query = sqlx::query_as::<_, Row>(AssertSqlSafe(sql.to_string())).bind(host);
        let rows = match &cursor {
            ThreadCursor::Key(key) => query.bind(key),
            ThreadCursor::Root { root, last } => query.bind(root).bind(last),
            ThreadCursor::Date { created, id } => query.bind(created).bind(id),
        }
        .bind(i64::try_from(asked).unwrap_or(i64::MAX))
        .fetch_all(pool)
        .await
        .context("failed to read a page of comments")?;
        page.total = page.total.or(rows.first().and_then(|r| r.total));
        let last_page = rows.len() < asked;
        asked = (asked * 2).min(KEYS_AT_ONCE.max(limit));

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
    /// [`crate::batch::JOB_FORMAT`]; a job queued before it was numbered is 1.
    #[serde(default = "crate::batch::first_job_format")]
    v: u64,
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
        self.post_comment(new, None, None, None, user).await
    }

    /// [`Self::create_comment`], with the status the caller has already asked
    /// for ([`Self::status_of_new_comment`]) and the notice to queue with it.
    ///
    /// # Errors
    ///
    /// Those of [`Self::create_comment`], and the notice's; nothing is written
    /// then.
    pub async fn post_comment(
        &self,
        new: NewComment,
        fields: CommentFields,
        status: Option<CommentStatus>,
        notice: Option<CommentNotice<'_>>,
        user: &UserContext,
    ) -> Result<CommentItem> {
        Self::refuse_if_too_deep()?;
        let pool = &self.inner.pool;
        let host = match self.load_shown(new.host_id).await? {
            Some(host)
                if stands_alone(host.kind) && self.check_access(&host, "view", user).await? =>
            {
                host
            }
            _ => return Err(CommentRefused::HostNotFound.into()),
        };
        if host.stage_id != LIVE_STAGE_ID {
            return Err(CommentRefused::LiveOnly.into());
        }
        let (mode, item_type) = self.comment_rules(&host).await?;
        if mode != CommentMode::Open {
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
        let asked = item_type.clone();
        let checked = async {
            let fields = self
                .gate_comment_fields(&item_type, fields, None, user)
                .await?;
            self.check_new_comment(&new, item_type, fields).await
        };
        let checked = match checked.await {
            Ok(checked) => checked,
            Err(e) => return Err(self.or_unavailable(e, &asked, user).await),
        };
        self.authorize_new_file_references(None, &checked.refs, user)
            .await?;
        // Signed in, as the comment routes ask: a visitor's comments would all be
        // one author's, who would soon have earned the trust to skip review.
        if !user.authenticated
            || !crate::access::comment::may_post_comment(&crate::access::ViewerFacts::of(user))
        {
            return Err(CommentRefused::Denied.into());
        }
        let status = match status {
            Some(status) => status,
            None => self.status_of_new_comment(user).await?,
        };
        self.store_comment(new, checked, user.id, status, &host.language, notice, user)
            .await
    }

    /// Post a comment for `author` with `status`, deciding no access: what the
    /// site itself writes. The field rules and the place in the thread are
    /// those of [`Self::create_comment`].
    ///
    /// # Errors
    ///
    /// As [`Self::create_comment`].
    pub(crate) async fn create_comment_as(
        &self,
        new: NewComment,
        author: Uuid,
        status: CommentStatus,
        user: &UserContext,
    ) -> Result<CommentItem> {
        Self::refuse_if_too_deep()?;
        let Some(host) = self
            .load_shown(new.host_id)
            .await?
            .filter(|h| stands_alone(h.kind))
        else {
            return Err(CommentRefused::HostNotFound.into());
        };
        let (_, item_type) = self.comment_rules(&host).await?;
        let checked = self.check_new_comment(&new, item_type, None).await?;
        self.store_comment(new, checked, author, status, &host.language, None, user)
            .await
    }

    /// What the rules of the comment type refuse of a subject, a body and the
    /// fields the type adds, or `None`: what a form is told before it is saved,
    /// and what a save of the same values by `user` is refused with. `judged` says of
    /// which type, or of which comment an edit is.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn comment_problems(
        &self,
        subject: Option<&str>,
        body: &str,
        mut extra: CommentFields,
        judged: JudgedAs<'_>,
        user: &UserContext,
    ) -> Result<Option<super::InvalidFieldValues>> {
        let (stored, of_type, shown) = match judged {
            JudgedAs::Edit(id, shown) => (
                self.load(id).await?.filter(|i| i.kind == COMMENT_CODE),
                COMMENT_TYPE,
                Some(shown),
            ),
            JudgedAs::New(item_type) => (None, item_type, None),
        };
        let item_type = stored.as_ref().map_or(of_type, |i| i.item_type.as_str());
        let title = normalize_subject(subject).unwrap_or_default();
        let mut fields = stored
            .as_ref()
            .map_or_else(|| json!({}), |i| i.fields.clone());
        let format = fields[BODY]["format"]
            .as_str()
            .unwrap_or(DEFAULT_FORMAT)
            .to_string();
        if let Some(sent) = &mut extra {
            let unshown = self.unshown_links(user, item_type, &fields).await?;
            drop_unsent(sent, &unshown, &fields);
        }
        fields[BODY] = body_value(body, &format);
        put_fields(&mut fields, extra.as_ref());
        let checked = self
            .checked_file_references(
                item_type,
                stored.as_ref().map(|i| i.id),
                Some(&mut fields),
                stored.as_ref().map(|i| &i.fields),
                Titles {
                    input: &title,
                    stored: stored.as_ref().map(|i| i.title.as_str()),
                    status: None,
                    stored_status: stored.as_ref().map(|i| i.status),
                },
                LinkTargets::Comment(user, extra.as_ref(), shown),
            )
            .await;
        match checked {
            Ok(_) => Ok(None),
            Err(e) => {
                let e = match judged {
                    JudgedAs::New(item_type) => self.or_unavailable(e, item_type, user).await,
                    JudgedAs::Edit(..) => e,
                };
                e.downcast::<super::InvalidFieldValues>().map(Some)
            }
        }
    }

    /// `refused`, why a new comment of the type `item_type` by `user` is not taken, or
    /// [`CommentRefused::Unavailable`] when no comment of theirs could be: a plugin that
    /// guards fields is missing or fails, and hides a field the comment must fill in.
    async fn or_unavailable(
        &self,
        refused: anyhow::Error,
        item_type: &str,
        user: &UserContext,
    ) -> anyhow::Error {
        if !refused.is::<super::InvalidFieldValues>() && !refused.is::<super::WriteDenied>() {
            return refused;
        }
        let definition = self.definition_of(item_type).await.ok().flatten();
        let required: Vec<String> = definition
            .and_then(comment_fields::extra_definition)
            .iter()
            .flat_map(|definition| &definition.fields)
            .filter(|field| field.required)
            .map(|field| field.field_name.clone())
            .collect();
        for operation in ["view", "edit"] {
            // Asked first: the failure may be found only now.
            let may = self
                .field_access_decisions(user, item_type, &required, operation)
                .await;
            if may.values().any(|may| !may) && self.hides_every_field(user) {
                return CommentRefused::Unavailable.into();
            }
        }
        refused
    }

    /// The title and fields an import writes for a comment, by the rules of
    /// `item_type`, whose own fields get the values `extra` names; `stored` is
    /// the comment it changes.
    ///
    /// # Errors
    ///
    /// [`super::InvalidFieldValues`], or a statement's failure.
    pub(crate) async fn check_imported_comment(
        &self,
        new: &NewComment,
        item_type: &str,
        extra: CommentFields,
        stored: Option<(&str, &Value)>,
    ) -> Result<(String, Value, super::file_refs::FileReferences)> {
        if let Some(extra) = extra.as_ref().filter(|e| !e.is_empty()) {
            self.refuse_unknown_fields(item_type, extra).await?;
        }
        let title = normalize_subject(new.subject.as_deref()).unwrap_or_default();
        let mut fields = stored.map_or_else(|| json!({}), |(_, fields)| fields.clone());
        fields[BODY] = body_value(
            new.body.as_deref().unwrap_or_default(),
            new.body_format.as_deref().unwrap_or(DEFAULT_FORMAT),
        );
        if let Some(parent) = new.parent_id {
            fields[PARENT] = json!(parent);
        }
        put_fields(&mut fields, extra.as_ref());
        let (refs, _, _, kind) = self
            .checked_file_references(
                item_type,
                None,
                Some(&mut fields),
                stored.map(|(_, fields)| fields),
                Titles {
                    input: &title,
                    stored: stored.map(|(title, _)| title),
                    status: None,
                    stored_status: None,
                },
                LinkTargets::Now(None),
            )
            .await?;
        if kind.as_deref() != Some(COMMENT_KIND) {
            return Err(CommentRefused::NoCommentType.into());
        }
        Ok((title, fields, refs))
    }

    /// The title and fields of a new comment, by the rules of `item_type`, its
    /// type, whose own fields are `extra`.
    async fn check_new_comment(
        &self,
        new: &NewComment,
        item_type: String,
        extra: CommentFields,
    ) -> Result<CheckedComment> {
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
        put_fields(&mut fields, extra.as_ref());
        let (refs, _, _, kind) = self
            .checked_file_references(
                &item_type,
                None,
                Some(&mut fields),
                None,
                Titles {
                    input: &title,
                    stored: None,
                    status: None,
                    stored_status: None,
                },
                LinkTargets::Now(None),
            )
            .await?;
        if kind.as_deref() != Some(COMMENT_KIND) {
            return Err(CommentRefused::NoCommentType.into());
        }
        Ok(CheckedComment {
            item_type,
            title,
            fields,
            refs,
        })
    }

    /// Store a checked comment, place it, count it and tell of it.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    async fn store_comment(
        &self,
        new: NewComment,
        checked: CheckedComment,
        author: Uuid,
        status: CommentStatus,
        language: &str,
        notice: Option<CommentNotice<'_>>,
        user: &UserContext,
    ) -> Result<CommentItem> {
        let CheckedComment {
            item_type,
            title,
            fields,
            refs,
        } = checked;
        let host = new.host_id;
        let tap = "tap_comment_insert";
        let public = self
            .public_view(tap, &item_type, &fields, &Value::Null)
            .await?;
        let input = CreateItem {
            item_type,
            title,
            author_id: author,
            status: Some(status.as_i16()),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(fields),
            stage_id: Some(LIVE_STAGE_ID),
            language: Some(language.to_string()),
            log: None,
        };

        let id = Uuid::now_v7();
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a comment")?;
        if !hold_writer(&mut tx, author).await? {
            return Err(CommentRefused::Denied.into());
        }
        match hold_host(&mut tx, host).await? {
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
        move_counts(&mut tx, host, 0, 1).await?;
        let locked = std::time::Instant::now();
        let (key, seen) = allocate(&mut tx, host, new.parent_id).await?;
        Item::create_in(
            &mut tx,
            id,
            input,
            &crate::content::item_alias::AliasWrite::Keep,
            Some(&refs),
            None,
            None,
            None,
            None,
            Some(self.adoption(None)),
            Some(crate::models::item::Place::Host(host, &key)),
        )
        .await?;
        if seen && status.is_visible() {
            move_counts(&mut tx, host, 1, 0).await?;
        }
        let made = comment_in(&mut *tx, id)
            .await?
            .context("the comment just posted is gone")?;
        let woken = queue_notice(&mut tx, notice, None, &made.comment).await?;
        tx.commit().await.context("failed to commit a comment")?;
        if let Some(email) = woken {
            email.wake();
        }
        let micros = |d: std::time::Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        debug!(
            target: "trovato::comment_lock",
            wait_us = micros(locked - asked),
            hold_us = micros(locked.elapsed()),
            "a comment held its host's count"
        );

        self.comment_written("create", tap, &made, public, user)
            .await?;
        Ok(made)
    }

    /// The status a comment `user` posts gets, by the rules of the comment
    /// routes ([`CommentStatus::for_new_comment`]): the site's default, unless
    /// `skip comment approval` or the trust ladder excuses them.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn status_of_new_comment(&self, user: &UserContext) -> Result<CommentStatus> {
        let pool = &self.inner.pool;
        let default = CommentStatus::default_for_new_comments(pool).await;
        let skips = user.can("skip comment approval");
        if !default.awaits_review() || skips {
            return Ok(CommentStatus::for_new_comment(default, skips, 0, None));
        }
        let threshold = CommentStatus::trust_threshold(pool).await;
        let approved = match threshold {
            None => 0,
            Some(threshold) => Comment::approved_count_for_author(pool, user.id, threshold).await?,
        };
        Ok(CommentStatus::for_new_comment(
            default, skips, approved, threshold,
        ))
    }

    /// Whether `host` takes comments, by its own setting, else its type's, and
    /// the type a new comment on it is of.
    async fn comment_rules(&self, host: &Item) -> Result<(CommentMode, String)> {
        let row = ItemType::find_by_type(&self.inner.pool, &host.item_type).await?;
        let settings = row.as_ref().map(|t| &t.settings);
        let mode = effective_mode(
            host.comment_mode.as_deref(),
            CommentSettings::of(settings).mode,
        );
        Ok((mode, comment_fields::type_of(settings).to_string()))
    }

    /// The values `submitted` gives the fields the type `item_type` adds, a null
    /// taking one away, once `user` may write each: refused for a name the type
    /// adds no field by, for a field they may not write, whatever is sent for it
    /// and whatever is stored, and for a text in a format they may not use.
    /// `stored` is what an edited comment holds: a value sent as it is stored, and as
    /// `user` is shown it, is no change. An empty one for a link they are not shown is
    /// left out ([`Self::unshown_links`]).
    async fn gate_comment_fields(
        &self,
        item_type: &str,
        submitted: CommentFields,
        stored: Option<&Value>,
        user: &UserContext,
    ) -> Result<CommentFields> {
        let Some(mut submitted) = submitted.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        self.refuse_unknown_fields(item_type, &submitted).await?;
        self.refuse_unwritable_fields(item_type, &submitted, user, &["edit"])
            .await?;
        let stored = stored.unwrap_or(&Value::Null);
        let unshown = self.unshown_links(user, item_type, stored).await?;
        drop_unsent(&mut submitted, &unshown, stored);
        let stored: Map<String, Value> = submitted
            .keys()
            .filter(|name| !unshown.contains(name))
            .filter_map(|name| Some((name.clone(), stored.get(name)?.clone())))
            .collect();
        let formats = super::submission::permitted_text_formats(user);
        let allowed = |value: &Value| {
            value["format"]
                .as_str()
                .is_none_or(|format| formats.iter().any(|f| f == format))
        };
        for (name, value) in &submitted {
            let written = match value {
                Value::Array(values) => values.iter().all(allowed),
                value => allowed(value),
            };
            if !written && stored.get(name) != Some(value) {
                return Err(CommentRefused::Format.into());
            }
        }
        // A null for what is not there changes nothing, whoever sends it.
        let submitted: Map<String, Value> = submitted
            .into_iter()
            .filter(|(name, value)| !value.is_null() || stored.contains_key(name))
            .collect();
        let gated = self
            .gate_field_writes_for(
                user,
                item_type,
                Some(&Value::Object(submitted)),
                Some(&Value::Object(stored)),
                None,
            )
            .await?;
        Ok(match gated {
            Some(Value::Object(fields)) => Some(fields),
            _ => None,
        })
    }

    /// Refuse a value for a field of `submitted` that `user` may do none of
    /// `operations` to, by the field's name alone: a refusal that came only when
    /// the value differs from the stored one would tell a writer who may not see
    /// the field what it holds, or whether it holds anything.
    async fn refuse_unwritable_fields(
        &self,
        item_type: &str,
        submitted: &Map<String, Value>,
        user: &UserContext,
        operations: &[&str],
    ) -> Result<()> {
        let mut refused: Vec<String> = submitted.keys().cloned().collect();
        for operation in operations {
            if refused.is_empty() {
                return Ok(());
            }
            let may = self
                .field_access_decisions(user, item_type, &refused, operation)
                .await;
            refused.retain(|name| may.get(name) != Some(&true));
        }
        if refused.is_empty() {
            return Ok(());
        }
        refused.sort();
        Err(super::WriteDenied::Fields(refused).into())
    }

    /// Refuse a value for what is no field the comment type `item_type` adds.
    async fn refuse_unknown_fields(
        &self,
        item_type: &str,
        submitted: &Map<String, Value>,
    ) -> Result<()> {
        let mut conn = self.inner.pool.acquire().await?;
        let (definitions, ..) =
            super::file_refs::load_type_checks(&mut conn, item_type, None).await?;
        let known = |name: &String| {
            definitions
                .iter()
                .any(|d| d.field_name == *name && comment_fields::is_extra(d))
        };
        if submitted.keys().all(known) {
            return Ok(());
        }
        Err(CommentRefused::UnknownField.into())
    }

    /// The comment item `id`, whatever its status; `None` for anything else.
    /// It decides no access.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn comment(&self, id: Uuid) -> Result<Option<CommentItem>> {
        comment_in(&self.inner.pool, id).await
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
        self.change_comment(id, change, None, None, true, None, user)
            .await
    }

    /// [`Self::update_comment`], queueing `notice` with it. With `ask` false it
    /// decides no access: the caller has, or it is the site's own write. `shown` are the
    /// links the form showed that gives `extra`, `None` when it is no form's.
    ///
    /// # Errors
    ///
    /// As [`Self::update_comment`].
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    pub(crate) async fn change_comment(
        &self,
        id: Uuid,
        change: CommentChange,
        extra: CommentFields,
        shown: Option<&Map<String, Value>>,
        ask: bool,
        notice: Option<CommentNotice<'_>>,
        user: &UserContext,
    ) -> Result<Option<CommentItem>> {
        let Some(item) = self
            .comment_to_write(id, ask.then_some("edit"), user)
            .await?
        else {
            return Ok(None);
        };
        let sent = extra.clone();
        let extra = self
            .gate_comment_fields(&item.item_type, extra, Some(&item.fields), user)
            .await?;
        let edited = |stored: &Value| {
            let rewritten = change.body.is_some() || change.body_format.is_some();
            if !rewritten && extra.is_none() {
                return None;
            }
            let mut fields = stored.clone();
            put_fields(&mut fields, extra.as_ref());
            if !rewritten {
                return Some(fields);
            }
            let stored = &stored[BODY];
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
        let sent = sent.as_ref();
        self.save_comment(&item, input, edited, sent, shown, None, notice, user)
            .await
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
        let Some(item) = self.comment_to_write(id, Some("edit"), user).await? else {
            return Ok(None);
        };
        self.refuse_stage(&item, stage, input.stage_id).await?;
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
        // A whole item sent back as it was read holds the fields its reader may
        // see and not change: those are judged by their values below. One they may
        // not see either is refused whatever is sent for it.
        if let Some(Value::Object(sent)) = &input.fields {
            let mut added = sent.clone();
            added.retain(|name, _| !comment_fields::OWN.contains(&name.as_str()));
            // Nobody may see what is held under the name of no field, which says
            // nothing of who may write it.
            let names: Vec<String> = added.keys().cloned().collect();
            for name in self.undeclared_on(&item.item_type, &names).await {
                added.remove(&name);
            }
            self.refuse_unwritable_fields(&item.item_type, &added, user, &["edit", "view"])
                .await?;
        }
        let given = input.fields.take();
        let sent = given.as_ref().and_then(Value::as_object);
        let mut unshown = Vec::new();
        if sent.is_some() {
            unshown = self
                .unshown_links(user, &item.item_type, &item.fields)
                .await?;
        }
        let mut submitted = self
            .gate_field_writes_for(
                user,
                &item.item_type,
                given.as_ref(),
                Some(&without(&item.fields, &unshown)),
                None,
            )
            .await?;
        if let Some(Value::Object(submitted)) = &mut submitted {
            drop_unsent(submitted, &unshown, &item.fields);
            unshown.retain(|name| !submitted.contains_key(name));
        }
        // What says where it is, and that it was erased, no save changes, nor a link
        // its writer is not shown and says nothing of.
        let edited = |stored: &Value| {
            let mut fields = submitted.clone()?;
            if let Some(fields) = fields.as_object_mut() {
                for kept in [PARENT, TOMBSTONE]
                    .into_iter()
                    .chain(unshown.iter().map(String::as_str))
                {
                    match stored.get(kept) {
                        Some(value) => fields.insert(kept.to_string(), value.clone()),
                        None => fields.remove(kept),
                    };
                }
            }
            Some(fields)
        };
        if self
            .save_comment(&item, input, edited, sent, None, expected, None, user)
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
    /// none, refused when the comment rule denies `operation`; `None` for one
    /// that is not asked.
    async fn comment_to_write(
        &self,
        id: Uuid,
        operation: Option<&str>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        Self::refuse_if_too_deep()?;
        let Some(item) = self.load(id).await?.filter(|i| i.kind == COMMENT_CODE) else {
            return Ok(None);
        };
        if !self.still_there(id).await? {
            return Ok(None);
        }
        if let Some(operation) = operation
            && !self.check_access(&item, operation, user).await?
        {
            return Err(CommentRefused::Denied.into());
        }
        Ok(Some(item))
    }

    /// Check and store a comment's update, and move the counts by what its
    /// status changes. `edited` makes the new fields of the stored ones, or
    /// `None` when they stay: asked for the check, and again of the locked row,
    /// so an edit builds on what another has just stored. `sent` is what `user` sent
    /// for the fields, before the links they are not shown were put back, and `shown` the
    /// links the form showed them.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    async fn save_comment(
        &self,
        item: &Item,
        mut input: UpdateItem,
        edited: impl Fn(&Value) -> Option<Value>,
        sent: Option<&Map<String, Value>>,
        shown: Option<&Map<String, Value>>,
        expected: Option<Uuid>,
        notice: Option<CommentNotice<'_>>,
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
        let (refs, mut check, _, _) = self
            .checked_file_references(
                &item.item_type,
                Some(item.id),
                input.fields.as_mut(),
                Some(&item.fields),
                Titles {
                    input: &title,
                    stored: Some(&item.title),
                    status: input.status,
                    stored_status: Some(item.status),
                },
                LinkTargets::Comment(user, sent, shown),
            )
            .await?;
        let tap = "tap_comment_update";
        let public = match &input.fields {
            Some(fields) => {
                self.public_view(tap, &item.item_type, fields, &item.fields)
                    .await?
            }
            None => None,
        };
        let refs = input.fields.is_some().then_some(&refs);
        if let Some(refs) = refs {
            let had = super::file_refs::extract_file_references(&item.fields, check.definitions());
            self.authorize_new_file_references(Some((item.id, &had)), refs, user)
                .await?;
        }

        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a comment's update")?;
        // Before any other lock. An account that is gone is refused by the
        // foreign key of the revision the update writes.
        hold_writer(&mut tx, user.id).await?;
        if let Some(status) = input.status {
            // Before the comment's own row, in the order every write takes.
            if !count_status(&mut tx, item.id, status).await? {
                return Ok(None);
            }
        }
        let Some(current) = Item::lock_row(&mut tx, item.id).await? else {
            return Ok(None);
        };
        let before = match &notice {
            Some(_) => comment_in(&mut *tx, item.id).await?,
            None => None,
        };
        if current.fields != item.fields {
            let given = std::mem::replace(&mut input.fields, fields(&current.fields));
            if let (Some(fields), Some(given)) = (&mut input.fields, &given) {
                check.links_moved(fields, given, &item.fields, &current.fields);
            }
        }
        let found = Item::update_in(
            &mut tx,
            item.id,
            user.id,
            input,
            &crate::content::item_alias::AliasWrite::Keep,
            refs,
            None,
            None,
            Some(&check),
            Some(self.adoption(None)),
            expected,
            None,
            None,
            None,
        )
        .await?;
        if !found {
            return Ok(None);
        }
        let Some(saved) = comment_in(&mut *tx, item.id).await? else {
            return Ok(None);
        };
        let woken = queue_notice(
            &mut tx,
            notice,
            before.as_ref().map(|b| &b.comment),
            &saved.comment,
        )
        .await?;
        tx.commit()
            .await
            .context("failed to commit a comment's update")?;
        self.invalidate(item.id);
        if let Some(email) = woken {
            email.wake();
        }
        self.comment_written("update", tap, &saved, public, user)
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
        self.remove_comment(id, true, user).await
    }

    /// [`Self::delete_comment`]; with `ask` false it decides no access: the
    /// caller has, or it is the site's own write.
    ///
    /// # Errors
    ///
    /// As [`Self::delete_comment`].
    pub(crate) async fn remove_comment(
        &self,
        id: Uuid,
        ask: bool,
        user: &UserContext,
    ) -> Result<bool> {
        if self
            .comment_to_write(id, ask.then_some("delete"), user)
            .await?
            .is_none()
        {
            return Ok(false);
        }
        let Some(existing) = self.comment(id).await? else {
            return Ok(false);
        };
        self.dispatch_comment_tap("tap_comment_delete", &existing, None, user)
            .await?;

        let host = existing.comment.item_id;
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start a comment's delete")?;
        let Some(gone) = remove_in(&mut tx, host, id).await? else {
            return Ok(false);
        };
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
            || self.comment_rules(&host).await?.0 == CommentMode::Hidden
        {
            return Ok(ThreadPage::default());
        }
        read_thread(&self.inner.pool, host.id, order, after, limit).await
    }

    /// The comments of `ids` on an item `user` may view, with every comment
    /// above them there: what [`Self::comment_access_facts`] reads to view one,
    /// in one statement and one batch of access decisions for all of them.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub(super) async fn comments_on_viewable(
        &self,
        ids: &[Uuid],
        user: &UserContext,
    ) -> Result<HashSet<Uuid>> {
        let on: Vec<(Uuid, Uuid)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT c.id, c.host_id FROM item c WHERE c.id = ANY($1) AND c.kind = {COMMENT_CODE} \
             AND c.host_id IS NOT NULL AND c.thread IS NOT NULL{} AND (strpos(c.thread, '.') = 0 OR \
             (SELECT count(*) FROM item a WHERE a.host_id = c.host_id AND a.kind = {COMMENT_CODE} \
             AND a.thread >= split_part(c.thread, '.', 1) AND a.thread < c.thread \
             AND starts_with(c.thread, a.thread || '.')) \
             = length(c.thread) - length(replace(c.thread, '.', '')))",
            crate::tenant_scope::sql_filter("c.tenant_id")
        )))
        .bind(ids)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to read the items comments are on")?;
        let mut hosts: Vec<Uuid> = on.iter().map(|(_, host)| *host).collect();
        hosts.sort_unstable();
        hosts.dedup();
        let mut hosts = self.load_many(&hosts).await?;
        // Only an item with a page of its own takes comments.
        hosts.retain(|h| stands_alone(h.kind));
        let facts = self.access_facts_batch(&hosts, "view", user).await?;
        let open: HashSet<Uuid> = hosts
            .iter()
            .zip(&facts)
            .filter(|(_, facts)| crate::access::decide_item_access(facts).allowed)
            .map(|(host, _)| host.id)
            .collect();
        Ok(on
            .into_iter()
            .filter(|(_, host)| open.contains(host))
            .map(|(id, _)| id)
            .collect())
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
            if let Some(host) = host.filter(|h| stands_alone(h.kind)) {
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
    /// `comment` table was sent, with the fields its type adds under `fields`
    /// and what everybody is shown of them under `public_fields`, and to the item
    /// tap of the same moment for the plugins that hear of comment items
    /// ([`super::item_taps`]), as the item it is. `public` is what was decided of a
    /// visitor before the write, when it was asked.
    async fn dispatch_comment_tap(
        &self,
        tap: &str,
        comment: &CommentItem,
        public: Option<PublicView>,
        user: &UserContext,
    ) -> Result<()> {
        // Nothing is asked for a payload no plugin is sent.
        if self.inner.dispatcher.registry().has_tap(tap) {
            // Of a type that cannot be read a plugin is told no added field, and
            // nothing of who sees them.
            let definition = self.definition_of(&comment.item_type).await;
            let definition = definition.unwrap_or_else(|e| {
                let item_type = comment.item_type.as_str();
                tracing::error!(error = %e, item_type, "failed to read a comment type");
                None
            });
            let definition = definition.and_then(comment_fields::extra_definition);
            let added = definition.map(|d| d.fields).unwrap_or_default();
            let mut fields = comment.fields.clone();
            fields.retain(|name, _| added.iter().any(|f| f.field_name == *name));
            let public = self.public_values(comment, &added, public).await;
            let public = (!added.is_empty()).then_some(public);
            let json = comment
                .payload(&fields, public)
                .context("serialize comment")?;
            self.dispatch_write_tap(tap, &json, user).await;
        }
        let comment = &comment.comment;
        let item_tap = match tap {
            "tap_comment_insert" => "tap_item_insert",
            "tap_comment_update" => "tap_item_update",
            "tap_comment_delete" => "tap_item_delete",
            _ => return Ok(()),
        };
        // The item is read only when a plugin hears of comments.
        if self.kind_heard(item_tap, COMMENT_CODE).await.is_some()
            && let Some(item) = self.load(comment.id).await?
        {
            let json = serde_json::to_string(&item).context("serialize a comment's item")?;
            self.dispatch_item_tap(item_tap, COMMENT_CODE, &json, user)
                .await;
        }
        Ok(())
    }

    /// A visitor of the request's site who is not signed in, with what the
    /// anonymous role holds there; with nothing where that cannot be read, who is
    /// shown no more.
    async fn a_visitor(&self) -> UserContext {
        use crate::models::Role;
        let site = crate::tenant_scope::tenant()
            .filter(|site| *site != crate::models::tenant::DEFAULT_TENANT_ID);
        let held = match site {
            Some(site) => Role::site_anonymous_permissions(&self.inner.pool, site).await,
            None => {
                let role = crate::models::role::well_known::ANONYMOUS_ROLE_ID;
                Role::get_permissions(&self.inner.pool, role).await
            }
        };
        let mut visitor = UserContext::anonymous();
        visitor.permissions = held.unwrap_or_else(|e| {
            tracing::error!(error = %e, "failed to read what a visitor may do");
            Vec::new()
        });
        visitor
    }

    /// The fields among `names` that a comment of the type `item_type` adds and
    /// `viewer` may view, by the decision its pages ask, for the type and not for one
    /// comment: a name the type has no field of is not among them. An error is a
    /// type that cannot be read.
    pub(crate) async fn viewable_added_fields(
        &self,
        viewer: &UserContext,
        item_type: &str,
        names: &[String],
    ) -> Result<Vec<FieldDefinition>> {
        let types = self.inner.content_types.get().context("no item types")?;
        let mut adds = types
            .get_or_load(item_type)
            .await?
            .and_then(comment_fields::extra_definition)
            .map(|definition| definition.fields)
            .unwrap_or_default();
        adds.retain(|field| names.contains(&field.field_name));
        let names: Vec<String> = adds.iter().map(|f| f.field_name.clone()).collect();
        // What a page sends for a comment, which is in no group: a rule that
        // needs a role in one denies.
        let block = FieldAccessItem { groups: Vec::new() };
        let may = self
            .field_access_decisions_for(viewer, item_type, &names, "view", Some(&block))
            .await;
        adds.retain(|field| may.get(&field.field_name) == Some(&true));
        Ok(adds)
    }

    /// What a visitor may see of the fields a comment of the type `item_type` adds, asked
    /// before a write that gives one of them another value than it has in `stored`:
    /// `None` when none is given or no plugin hears of the comment by `tap`. What a
    /// plugin is told everybody is shown ([`Self::public_values`]) would otherwise lack
    /// a value the next page shows, and a spam check would never read it.
    ///
    /// # Errors
    ///
    /// [`CommentRefused::Unavailable`] when a plugin that guards fields is missing or
    /// does not answer; a type that cannot be read.
    async fn public_view(
        &self,
        tap: &str,
        item_type: &str,
        fields: &Value,
        stored: &Value,
    ) -> Result<Option<PublicView>> {
        let given = |name: &String| {
            let (new, old) = (&fields[name.as_str()], &stored[name.as_str()]);
            comment_fields::says_something(new) && new != old
        };
        let own = |name: &String| comment_fields::OWN.contains(&name.as_str());
        let mut held = fields.as_object().into_iter().flat_map(Map::keys);
        if !held.any(|name| !own(name) && given(name))
            || !self.inner.dispatcher.registry().has_tap(tap)
        {
            return Ok(None);
        }
        let definition = self.definition_of(item_type).await?;
        let added = definition.and_then(comment_fields::extra_definition);
        let names: Vec<String> = told_to_plugins(added.iter().flat_map(|d| &d.fields))
            .map(|field| field.field_name.clone())
            .collect();
        if !names.iter().any(given) {
            return Ok(None);
        }
        let visitor = self.a_visitor().await;
        let may = self
            .answered_field_decisions(&visitor, item_type, &names, "view", None, false)
            .await
            .ok_or(CommentRefused::Unavailable)?;
        Ok(Some(PublicView { visitor, may }))
    }

    /// What a visitor who is not signed in is shown of the fields `added` that
    /// the type of `comment` adds, value by value: a field limited to some roles is
    /// not in it, one that holds nothing for a visitor to see is null, and a link
    /// to an item they may not open is left out, its text included. No id is told:
    /// a link to an item has its text alone, or that item's title when it has none,
    /// and a reference to an item or a tag is not in it at all.
    async fn public_values(
        &self,
        comment: &CommentItem,
        added: &[FieldDefinition],
        decided: Option<PublicView>,
    ) -> Map<String, Value> {
        use crate::display::link_targets;
        let added: Vec<FieldDefinition> = told_to_plugins(added).cloned().collect();
        let names: Vec<String> = added.iter().map(|f| f.field_name.clone()).collect();
        if names.is_empty() {
            return Map::new();
        }
        let PublicView { visitor, may } = match decided {
            Some(decided) => decided,
            None => {
                let visitor = self.a_visitor().await;
                let may = self
                    .field_access_decisions(&visitor, &comment.item_type, &names, "view")
                    .await;
                PublicView { visitor, may }
            }
        };
        let public: Map<String, Value> = names
            .into_iter()
            .filter(|name| may.get(name) == Some(&true))
            .map(|name| {
                let value = comment.fields.get(&name).cloned().unwrap_or_default();
                (name, value)
            })
            .collect();
        let mut public = Value::Object(public);
        link_targets::as_texts(self, &visitor, &mut public, &added).await;
        let Value::Object(mut values) = public else {
            return Map::new();
        };
        for field in &added {
            // One whose links are all left out is as one that holds nothing.
            if may.get(&field.field_name) == Some(&true) {
                values
                    .entry(field.field_name.clone())
                    .or_insert(Value::Null);
            }
        }
        values
    }

    /// What follows a committed write: the host's pages are out of date, the
    /// plugins hear of it, and it is audited.
    async fn comment_written(
        &self,
        action: &str,
        tap: &str,
        written: &CommentItem,
        public: Option<PublicView>,
        user: &UserContext,
    ) -> Result<()> {
        let comment = &written.comment;
        self.purge_host(comment.item_id);
        self.dispatch_comment_tap(tap, written, public, user)
            .await?;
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
    fn a_cursor_reads_back_from_its_address() {
        let id = Uuid::now_v7();
        let root = |root: &str, last: &str| ThreadCursor::Root {
            root: root.to_string(),
            last: last.to_string(),
        };
        let date = ThreadCursor::Date { created: -5, id };
        let flat = ThreadOrder::Flat { newest_first: true };
        for (order, cursor, text) in [
            (
                ThreadOrder::OldestFirst,
                ThreadCursor::Key("1a.11/".into()),
                "1a.11/".to_string(),
            ),
            (
                ThreadOrder::NewestFirst,
                root("1a", "1a.11"),
                "1a.11".to_string(),
            ),
            (
                ThreadOrder::NewestFirst,
                root("1a", "19/"),
                "1a~19/".to_string(),
            ),
            (flat, date, format!("-5-{}", id.simple())),
        ] {
            assert_eq!(cursor.to_param(), text);
            assert_eq!(ThreadCursor::from_param(order, &text), Some(cursor));
        }
        for order in [ThreadOrder::OldestFirst, ThreadOrder::NewestFirst, flat] {
            for not in ["", "1A", "%", "1a' OR", "~", &"1".repeat(MAX_MOVED_KEY + 2)] {
                assert_eq!(ThreadCursor::from_param(order, not), None, "{not}");
            }
        }
    }

    #[test]
    fn a_page_that_starts_at_a_comment_has_it_first() {
        for (key, sibling_below) in [
            ("11", "10"),
            ("210", "1z.1z"),
            ("1a.11", "1a"),
            ("1a.210", "1a.1z.11"),
        ] {
            let comment: CommentItem = Row {
                id: Uuid::now_v7(),
                host_id: Uuid::nil(),
                author_id: Uuid::nil(),
                title: String::new(),
                item_type: "comment".to_string(),
                fields: json!({}),
                status: 1,
                created: 7,
                changed: 7,
                thread: key.to_string(),
                total: None,
            }
            .into();
            let ThreadCursor::Key(before) = cursor_before(ThreadOrder::OldestFirst, &comment)
            else {
                panic!("a key");
            };
            assert!(
                before.as_str() < key && sibling_below < before.as_str(),
                "{before} {key}"
            );
        }
    }

    #[test]
    fn the_comments_above_one_are_its_prefixes() {
        assert_eq!(ancestors("1a").count(), 0);
        assert_eq!(ancestors("1a.10.2zz").collect::<Vec<_>>(), ["1a", "1a.10"]);
    }
}
