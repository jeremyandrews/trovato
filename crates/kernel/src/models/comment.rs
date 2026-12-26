//! Comment model for threaded discussions on content items.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

/// Publication status of a comment.
///
/// Stored as the `smallint` `comment.status`. Two values existed before
/// moderation did — 0 unpublished, 1 published — and every new comment was
/// created as 1, so there was no way to hold one for review. The admin list
/// even labelled 0 as "Pending", which is what a moderator would call a comment
/// awaiting review rather than one they had already hidden.
///
/// Only [`Self::Published`] is publicly visible. Anything this enum does not
/// recognise is treated as invisible by [`Self::from_i16`], so an unknown value
/// in the column fails closed rather than being shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentStatus {
    /// Hidden by a moderator after the fact. Value 0.
    Unpublished,
    /// Visible on the site. Value 1.
    Published,
    /// Awaiting moderation, never shown. Value 2.
    Pending,
    /// Classified as spam. Never shown, kept rather than deleted so a false
    /// positive can be recovered and so a classifier has something to learn
    /// from. Value 3.
    Spam,
}

impl CommentStatus {
    /// The stored column value.
    pub fn as_i16(self) -> i16 {
        match self {
            Self::Unpublished => 0,
            Self::Published => 1,
            Self::Pending => 2,
            Self::Spam => 3,
        }
    }

    /// Read a stored column value.
    ///
    /// `None` for a value this build does not know, which callers must treat as
    /// not visible: a column written by a newer version must not become
    /// published by accident.
    pub fn from_i16(value: i16) -> Option<Self> {
        match value {
            0 => Some(Self::Unpublished),
            1 => Some(Self::Published),
            2 => Some(Self::Pending),
            3 => Some(Self::Spam),
            _ => None,
        }
    }

    /// Whether a comment with this status is shown to the public.
    pub fn is_visible(self) -> bool {
        matches!(self, Self::Published)
    }

    /// Whether this status is one a moderation queue should surface.
    pub fn awaits_review(self) -> bool {
        matches!(self, Self::Pending)
    }

    /// Human-readable label, used by the admin screens.
    pub fn label(self) -> &'static str {
        match self {
            Self::Unpublished => "Unpublished",
            Self::Published => "Published",
            Self::Pending => "Pending review",
            Self::Spam => "Spam",
        }
    }

    /// The status a newly posted comment gets, from the `comment_default_status`
    /// site setting.
    ///
    /// Only `published` and `pending` are meaningful answers, so those are the
    /// only two accepted. Unset means [`Self::Published`], which is what every
    /// comment did before this setting existed — upgrading a site must not
    /// silently start holding its comments.
    ///
    /// A value that is set but unrecognised resolves to [`Self::Pending`], which
    /// is the recoverable direction: a comment wrongly held is sitting in a
    /// queue, while a comment wrongly published is already on the site.
    pub async fn default_for_new_comments(pool: &PgPool) -> Self {
        let configured = crate::models::SiteConfig::get(pool, DEFAULT_STATUS_KEY)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(str::to_string));

        match configured.as_deref() {
            None => Self::Published,
            Some("published") => Self::Published,
            Some("pending") => Self::Pending,
            Some(other) => {
                tracing::warn!(
                    value = %other,
                    "unrecognised {DEFAULT_STATUS_KEY}; holding new comments for review"
                );
                Self::Pending
            }
        }
    }

    /// The status a new comment gets, given everything that can excuse it from the
    /// review queue.
    ///
    /// Pure, so the precedence is testable without a database:
    ///
    /// 1. If the site publishes immediately, nothing else matters.
    /// 2. `skip comment approval` (or admin) bypasses the queue.
    /// 3. Otherwise an author with at least `threshold` approved comments bypasses
    ///    it too — the trust ladder. `None` means the ladder is off.
    ///
    /// The ladder only ever *promotes* out of pending. It cannot publish a comment
    /// on a site that holds nothing, and it cannot hold one on a site that
    /// publishes everything.
    pub fn for_new_comment(
        site_default: Self,
        may_skip_approval: bool,
        approved_comments: i64,
        threshold: Option<i64>,
    ) -> Self {
        if !site_default.awaits_review() {
            return site_default;
        }

        if may_skip_approval {
            return Self::Published;
        }

        match threshold {
            Some(threshold) if approved_comments >= threshold => Self::Published,
            _ => site_default,
        }
    }

    /// How many approved comments an author needs to skip the queue.
    ///
    /// `None` when the ladder is disabled: an explicit `0`, or a value that is not
    /// a positive number. A ladder nobody can parse should not hand out bypasses.
    pub async fn trust_threshold(pool: &PgPool) -> Option<i64> {
        let configured = crate::models::SiteConfig::get(pool, TRUST_THRESHOLD_KEY)
            .await
            .ok()
            .flatten();

        let threshold = match configured {
            None => DEFAULT_TRUST_THRESHOLD,
            Some(value) => match value.as_i64().or_else(|| value.as_str()?.parse().ok()) {
                Some(parsed) => parsed,
                None => {
                    tracing::warn!(
                        value = %value,
                        "unrecognised {TRUST_THRESHOLD_KEY}; disabling the trust ladder"
                    );
                    return None;
                }
            },
        };

        (threshold > 0).then_some(threshold)
    }
}

/// Site setting naming the status new comments are created with.
pub const DEFAULT_STATUS_KEY: &str = "comment_default_status";

/// Site setting saying whether a content author is e-mailed when a comment on
/// their content becomes visible. Unset means on, which is what every site did
/// before the setting existed; `false` turns the notice off (a site imported
/// from one that never mailed its authors).
pub const NOTIFY_AUTHORS_KEY: &str = "comment_notify_authors";

/// Whether content authors are e-mailed about new comments
/// ([`NOTIFY_AUTHORS_KEY`]). Read by both notice paths, posting and approval,
/// through `routes::comment::comment_mail_context`.
///
/// Only an explicit `false` turns it off: unset, unreadable or anything else
/// keeps the behaviour sites had before the setting existed.
pub async fn notify_authors(pool: &PgPool) -> bool {
    !matches!(
        crate::models::SiteConfig::get(pool, NOTIFY_AUTHORS_KEY).await,
        Ok(Some(serde_json::Value::Bool(false)))
    )
}

/// Site setting naming how many approved comments earn an author the queue
/// bypass. `0` disables the ladder.
pub const TRUST_THRESHOLD_KEY: &str = "comment_trust_threshold";

/// Default trust threshold: three approved comments.
///
/// Low on purpose. The ladder is not a security boundary — the classifier still
/// runs on every comment and can take a published one down — it is a latency
/// exemption for people who have already been read by a human three times.
pub const DEFAULT_TRUST_THRESHOLD: i64 = 3;

/// Comment record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Comment {
    /// Unique identifier (UUIDv7).
    pub id: Uuid,

    /// Parent item ID.
    pub item_id: Uuid,

    /// Parent comment ID (NULL for top-level comments).
    pub parent_id: Option<Uuid>,

    /// Author user ID.
    pub author_id: Uuid,

    /// Optional plain text subject, shown as a heading above the body.
    ///
    /// Never stored empty (empty and whitespace-only submissions become
    /// `None`, see [`normalize_subject`]) and never rendered through a text
    /// format: it is plain text, always escaped where a template prints it.
    pub subject: Option<String>,

    /// Comment body.
    pub body: String,

    /// Text format for the body.
    pub body_format: String,

    /// Publication status. See [`CommentStatus`], which this is the stored
    /// form of.
    pub status: i16,

    /// Unix timestamp when created.
    pub created: i64,

    /// Unix timestamp when last changed.
    pub changed: i64,

    /// An erased comment retained to connect surviving replies.
    #[serde(default)]
    pub tombstone: bool,

    /// Thread depth for display.
    pub depth: i16,
}

/// Input for creating a comment.
///
/// `subject` is already normalized (trimmed, empty turned into `None`) and
/// length-checked by the caller — see [`normalize_subject`] and
/// [`subject_too_long`] — so this layer trusts what it is given, the same way
/// it already trusts `body_format` and `status`.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateComment {
    pub item_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub author_id: Uuid,
    pub subject: Option<String>,
    pub body: String,
    pub body_format: Option<String>,
    pub status: Option<i16>,
}

/// Input for updating a comment.
///
/// `subject: None` leaves the stored subject untouched; `Some(None)` clears
/// it; `Some(Some(s))` replaces it with `s`, already normalized. This is one
/// level of `Option` deeper than `body`, because unlike the body a subject is
/// allowed to not exist at all, and an update has to be able to say "no
/// change" without also being unable to say "no subject".
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateComment {
    pub body: Option<String>,
    pub body_format: Option<String>,
    pub status: Option<i16>,
    pub subject: Option<Option<String>>,
}

/// The limit the `comment_subject_length` CHECK constraint also enforces.
///
/// Checked here first so a submission over the limit gets a clean 400 rather
/// than a database error surfacing as a 500.
pub const SUBJECT_MAX_CHARS: usize = 255;

/// Trim a submitted subject and turn an empty (or whitespace-only) one into
/// `None`: "no subject" and "a subject of nothing" are the same thing, and a
/// template that tested for an empty string rather than absence would print a
/// heading with nothing in it.
///
/// Called once, here, rather than at every call site, so the rule cannot
/// drift between the create and the edit path.
pub fn normalize_subject(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A comment with neither a subject nor a body: nothing to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoSubjectOrBody;

impl NoSubjectOrBody {
    /// The refusal as a form or an API client shows it.
    pub const MESSAGE: &'static str = "A comment needs a subject or a body.";
}

impl std::fmt::Display for NoSubjectOrBody {
    /// The refusal as an import report lists it, beside the other record
    /// errors, which start in lower case.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a comment needs a subject or a body")
    }
}

impl std::error::Error for NoSubjectOrBody {}

/// The one rule for what a comment must hold: a subject or a body, either
/// will do. `subject` is the [`normalize_subject`]d one; a subject or a body
/// of nothing but whitespace counts as none.
///
/// Import, the comment forms (new comment and edit), the moderation form and
/// the JSON API all ask this, so the rule cannot drift between them. Older
/// sites (Drupal 4 and 5) stored comments with a subject and no body, and a
/// migrated site keeps them.
pub fn require_subject_or_body(subject: Option<&str>, body: &str) -> Result<(), NoSubjectOrBody> {
    if subject.is_some_and(|s| !s.trim().is_empty()) || !body.trim().is_empty() {
        Ok(())
    } else {
        Err(NoSubjectOrBody)
    }
}

/// Whether an already-[`normalize_subject`]d subject is within the stored
/// length limit. Counts characters, not bytes, so the limit means the same
/// thing to the person typing as it does to the column.
pub fn subject_too_long(subject: &str) -> bool {
    subject.chars().count() > SUBJECT_MAX_CHARS
}

impl Comment {
    /// Create a new comment.
    pub async fn create<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        input: CreateComment,
    ) -> Result<Self> {
        let id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let body_format = input
            .body_format
            .unwrap_or_else(|| "filtered_html".to_string());
        let status = input
            .status
            .unwrap_or_else(|| CommentStatus::Published.as_i16());

        // The comment takes its item's site, and only an item the request's
        // site can see takes one: on another site's item nothing is written.
        let comment = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            "INSERT INTO comment (id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tenant_id) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, tenant_id FROM item WHERE id = $2{} \
             RETURNING id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .bind(input.item_id)
        .bind(input.parent_id)
        .bind(input.author_id)
        .bind(&input.subject)
        .bind(&input.body)
        .bind(&body_format)
        .bind(status)
        .bind(now)
        .bind(now)
        .fetch_optional(executor)
        .await
        .context("failed to create comment")?;

        comment.ok_or_else(|| anyhow::anyhow!("item not found: {}", input.item_id))
    }

    /// Find a comment by ID.
    pub async fn find_by_id<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        id: Uuid,
    ) -> Result<Option<Self>> {
        // Another site's comment does not exist in this request's site.
        let comment = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            "SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth FROM comment WHERE id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_optional(executor)
        .await
        .context("failed to fetch comment by id")?;

        Ok(comment)
    }

    /// List comments for an item (threaded order, oldest thread first).
    pub async fn list_for_item(pool: &PgPool, item_id: Uuid) -> Result<Vec<Self>> {
        Self::list_for_item_ordered(pool, item_id, false).await
    }

    /// List an item's published comments in thread order: each reply under its
    /// parent, replies in the order they were written, and the threads oldest
    /// first or, with `newest_first`, newest first.
    ///
    /// Newest first reverses the threads, not the thread: Drupal 6 sorted its
    /// thread path descending, which put every reply above the comment it
    /// answers. Ties on the second are broken by id, so the order is stable.
    pub async fn list_for_item_ordered(
        pool: &PgPool,
        item_id: Uuid,
        newest_first: bool,
    ) -> Result<Vec<Self>> {
        let comments = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            r#"
            WITH RECURSIVE comment_tree AS (
                -- Base case: top-level comments
                SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth,
                       -- One key per level: the time, zero-padded so text order is
                       -- time order, then the id to break a tie. The top level
                       -- counts down from a far future instant when newest first.
                       ARRAY[lpad((CASE WHEN $3 THEN 99999999999 - created ELSE created END)::text, 12, '0') || id::text] AS sort_path
                FROM comment
                WHERE item_id = $1 AND parent_id IS NULL AND status = $2{tenant}

                UNION ALL

                -- Recursive case: replies
                SELECT c.id, c.item_id, c.parent_id, c.author_id, c.subject, c.body, c.body_format, c.status, c.created, c.changed, c.tombstone, c.depth,
                       ct.sort_path || (lpad(c.created::text, 12, '0') || c.id::text)
                FROM comment c
                JOIN comment_tree ct ON c.parent_id = ct.id
                WHERE c.status = $2
            )
            SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth
            FROM comment_tree
            ORDER BY sort_path COLLATE "C"
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_id)
        .bind(CommentStatus::Published.as_i16())
        .bind(newest_first)
        .fetch_all(pool)
        .await
        .context("failed to list comments for item")?;

        Ok(comments)
    }

    /// List comments for an item with pagination (flat, newest first).
    pub async fn list_for_item_paged(
        pool: &PgPool,
        item_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        let comments = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            r#"
            SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth
            FROM comment
            WHERE item_id = $1 AND status = $4{tenant}
            ORDER BY created DESC
            LIMIT $2 OFFSET $3
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_id)
        .bind(limit)
        .bind(offset)
        .bind(CommentStatus::Published.as_i16())
        .fetch_all(pool)
        .await
        .context("failed to list comments for item")?;

        Ok(comments)
    }

    /// Count comments for an item.
    pub async fn count_for_item(pool: &PgPool, item_id: Uuid) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM comment WHERE item_id = $1 AND status = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_id)
        .bind(CommentStatus::Published.as_i16())
        .fetch_one(pool)
        .await
        .context("failed to count comments for item")?;

        Ok(count)
    }

    /// List all comments (for admin moderation).
    pub async fn list_all(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Self>> {
        let comments = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            r#"
            SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth
            FROM comment
            WHERE 1=1{tenant}
            ORDER BY created DESC
            LIMIT $1 OFFSET $2
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list all comments")?;

        Ok(comments)
    }

    /// Every comment an author wrote, newest first.
    ///
    /// Every status, including unpublished and spam: this is the author's own
    /// writing, and a data export that quietly omitted what a moderator hid would
    /// not be a copy of their data.
    pub async fn list_by_author(pool: &PgPool, author_id: Uuid) -> Result<Vec<Self>> {
        let comments = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            "SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, \
             created, changed, tombstone, depth FROM comment WHERE author_id = $1{} ORDER BY created DESC",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .fetch_all(pool)
        .await
        .context("failed to list comments by author")?;

        Ok(comments)
    }

    /// How many comments an author has, at any status.
    ///
    /// Distinct from [`Self::approved_count_for_author`], which counts published only
    /// because it feeds the trust ladder. This one answers "how much of my writing is
    /// here", which includes what a moderator hid.
    pub async fn count_by_author(pool: &PgPool, author_id: Uuid) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM comment WHERE author_id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .fetch_one(pool)
        .await
        .context("failed to count comments by author")?;

        Ok(count)
    }

    /// How many published comments an author has.
    ///
    /// The trust ladder's input. Counts published only: a pending, hidden or spam
    /// comment is not evidence of anything, which is what stops a spammer from
    /// earning trust by posting into the queue.
    pub async fn approved_count_for_author(pool: &PgPool, author_id: Uuid) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM comment WHERE author_id = $1 AND status = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .bind(CommentStatus::Published.as_i16())
        .fetch_one(pool)
        .await
        .context("failed to count approved comments for author")?;

        Ok(count)
    }

    /// List comments by status (for moderation).
    pub async fn list_by_status(
        pool: &PgPool,
        status: i16,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        let comments = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            r#"
            SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth
            FROM comment
            WHERE status = $1{tenant}
            ORDER BY created DESC
            LIMIT $2 OFFSET $3
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(status)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list comments by status")?;

        Ok(comments)
    }

    /// One page of the admin comment listing, and how many comments match.
    ///
    /// `status` narrows to one [`CommentStatus`]; `like` is an `ILIKE`
    /// pattern matched against the subject, the body and the author's name.
    /// Both are bound as parameters. `order_by` must come from the listing's
    /// own list of sortable columns (see `routes::admin_list`), never from
    /// the request; it may name the comment as `c` and its author as `u`.
    pub async fn admin_page(
        pool: &PgPool,
        status: Option<i16>,
        like: Option<&str>,
        order_by: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Self>, i64)> {
        let mut conditions = String::new();
        let mut n = 0;
        if status.is_some() {
            n += 1;
            conditions.push_str(&format!(" AND c.status = ${n}"));
        }
        if like.is_some() {
            n += 1;
            conditions.push_str(&format!(
                " AND (c.subject ILIKE ${n} OR c.body ILIKE ${n} OR u.name ILIKE ${n})"
            ));
        }
        conditions.push_str(&crate::tenant_scope::sql_filter("c.tenant_id"));
        let from = "FROM comment c LEFT JOIN users u ON u.id = c.author_id WHERE 1=1";
        // Ties: newest first, then the id; a sort by `c.created` needs only
        // the id after it.
        let ties = if order_by.starts_with("c.created ") {
            "c.id DESC"
        } else {
            "c.created DESC, c.id DESC"
        };
        let list_sql = format!(
            "SELECT c.id, c.item_id, c.parent_id, c.author_id, c.subject, c.body, c.body_format, \
             c.status, c.created, c.changed, c.tombstone, c.depth {from}{conditions} \
             ORDER BY {order_by}, {ties} LIMIT ${} OFFSET ${}",
            n + 1,
            n + 2
        );
        let count_sql = format!("SELECT COUNT(*) {from}{conditions}");

        let mut list = sqlx::query_as::<_, Comment>(AssertSqlSafe(list_sql));
        let mut count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(count_sql));
        if let Some(s) = status {
            list = list.bind(s);
            count = count.bind(s);
        }
        if let Some(l) = like {
            list = list.bind(l);
            count = count.bind(l);
        }
        let comments = list
            .bind(limit)
            .bind(offset)
            .fetch_all(pool)
            .await
            .context("failed to list the admin comment page")?;
        let total = count
            .fetch_one(pool)
            .await
            .context("failed to count the admin comment page")?;
        Ok((comments, total))
    }

    /// Count all comments.
    pub async fn count_all(pool: &PgPool) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM comment WHERE 1=1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .fetch_one(pool)
        .await
        .context("failed to count all comments")?;

        Ok(count)
    }

    /// Update a comment.
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateComment) -> Result<Option<Self>> {
        let mut conn = pool
            .acquire()
            .await
            .context("failed to acquire a connection")?;
        Self::update_in(&mut conn, id, input).await
    }

    /// [`Self::update`] on `conn`, which may be a transaction.
    ///
    /// The row is locked from the read to the write, and an update that
    /// touches the subject or the body is checked against
    /// [`require_subject_or_body`] on what it would store: a field the input
    /// leaves out keeps the stored value as it is now, not as the caller last
    /// saw it, so two edits that each leave one field cannot together leave
    /// neither.
    ///
    /// # Errors
    ///
    /// [`NoSubjectOrBody`] (in the `anyhow` error) when the update would
    /// leave the comment with neither; nothing is written then.
    pub async fn update_in(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        input: UpdateComment,
    ) -> Result<Option<Self>> {
        use sqlx::Connection;

        // A savepoint when `conn` is already in a transaction.
        let mut tx = conn.begin().await.context("failed to begin")?;
        let existing = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            "SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, \
             created, changed, tombstone, depth FROM comment WHERE id = $1{} FOR UPDATE",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to lock the comment")?;
        let Some(existing) = existing else {
            return Ok(None);
        };

        let now = chrono::Utc::now().timestamp();
        let content_changes = input.body.is_some() || input.subject.is_some();
        let body = input.body.unwrap_or(existing.body);
        let body_format = input.body_format.unwrap_or(existing.body_format);
        let status = input.status.unwrap_or(existing.status);
        // `None` (no `subject` key at all) leaves it alone; `Some(_)` replaces
        // it, including with `Some(None)` to clear it.
        let subject = input.subject.unwrap_or(existing.subject);
        // A status change alone is moderation, not an edit: it is not asked.
        if content_changes {
            require_subject_or_body(subject.as_deref(), &body)?;
        }

        let comment = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            r#"
            UPDATE comment
            SET body = $1, body_format = $2, status = $3, changed = $4, subject = $5
            WHERE id = $6{tenant}
            RETURNING id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(&body)
        .bind(&body_format)
        .bind(status)
        .bind(now)
        .bind(&subject)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to update comment")?;
        tx.commit().await.context("failed to commit")?;

        Ok(comment)
    }

    /// Delete a comment.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM comment WHERE id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete comment")?;

        Ok(result.rows_affected() > 0)
    }

    /// [`Self::delete`] inside the caller's transaction. Replies cascade by
    /// `ON DELETE CASCADE` on `parent_id`, as they do for [`Self::delete`].
    pub async fn delete_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM comment WHERE id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(&mut **tx)
        .await
        .context("failed to delete comment")?;

        Ok(result.rows_affected() > 0)
    }

    /// Get replies to a comment.
    pub async fn get_replies(pool: &PgPool, comment_id: Uuid) -> Result<Vec<Self>> {
        let comments = sqlx::query_as::<_, Comment>(AssertSqlSafe(format!(
            r#"
            SELECT id, item_id, parent_id, author_id, subject, body, body_format, status, created, changed, tombstone, depth
            FROM comment
            WHERE parent_id = $1 AND status = $2{tenant}
            ORDER BY created ASC
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(comment_id)
        .bind(CommentStatus::Published.as_i16())
        .fetch_all(pool)
        .await
        .context("failed to get replies")?;

        Ok(comments)
    }
}

// ---------------------------------------------------------------------------
// The statements of the rest of the kernel
// ---------------------------------------------------------------------------
//
// Everything below is a statement on the `comment` table that another part of
// the kernel needs: an erasure, an export, the static search index. They live
// here so that this file is the one place that knows how a comment is stored;
// `the_table_is_named_nowhere_else` holds the rest of the kernel to it. A
// fragment (`*_SQL`) is a condition a larger statement of the caller's holds.

/// The subject and body of a comment an anonymous visitor sees, for the item
/// it is on.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct VisibleText {
    /// The item.
    pub item_id: Uuid,
    /// The comment's subject.
    pub subject: Option<String>,
    /// The comment's body.
    pub body: String,
}

/// Whether account `$1` wrote any comment, on any site.
pub(crate) const WROTE_ANY_SQL: &str = "EXISTS (SELECT 1 FROM comment WHERE author_id = $1)";

/// Whether account `$1` wrote a comment on the item row named `i`.
pub(crate) const WROTE_ON_ITEM_SQL: &str =
    "EXISTS (SELECT 1 FROM comment c WHERE c.item_id = i.id AND c.author_id = $1)";

/// Whether the row of `vote` is on a comment of site `$2`.
pub(crate) const VOTE_IS_ON_SITE_SQL: &str = "EXISTS (SELECT 1 FROM comment c \
     WHERE vote.target_type='comment' AND c.id=vote.target_id AND c.tenant_id=$2)";

/// The comments of account `$1`, on site `$2` or on every site when it is
/// NULL, as the account's data export holds them: one JSON object a row.
pub(crate) const EXPORT_SQL: &str = "SELECT to_jsonb(entry) FROM (SELECT id,item_id,parent_id,subject,body,body_format,CASE status WHEN 0 THEN 'Unpublished' WHEN 1 THEN 'Published' WHEN 2 THEN 'Pending review' WHEN 3 THEN 'Spam' ELSE 'unknown ('||status||')' END AS status,created,changed FROM comment WHERE author_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY created DESC,id) entry";

/// How many comments hold a link matching `$1`, for a domain move.
pub(crate) const LINK_COUNT_SQL: &str = "SELECT COUNT(*) FROM comment WHERE body ~* $1";

/// The text around the first link matching `$1` in each of `$2` comments.
pub(crate) const LINK_EXAMPLES_SQL: &str = "SELECT substring(body FROM '(?i)(.{0,30}' || $1 || '.{0,40})') FROM comment WHERE body ~* $1 ORDER BY id LIMIT $2";

/// Rewrite every link matching `$1` in a comment to `$2`.
pub(crate) const LINK_UPDATE_SQL: &str =
    "UPDATE comment SET body = regexp_replace(body, $1, $2, 'gi') WHERE body ~* $1";

/// What deleting an account does to comments, as columns of one row: how many
/// it wrote, how many others wrote on its items, and how many of its own must
/// stay as placeholders for the replies to them. `$1` is the account.
pub(crate) const ERASURE_IMPACT_SQL: &str =
    "(SELECT count(*) FROM comment WHERE author_id=$1) AS comments,
           (SELECT count(*) FROM comment c JOIN item i ON i.id=c.item_id
            WHERE i.author_id=$1 AND c.author_id<>$1) AS other_comments,
           (SELECT count(*) FROM comment c JOIN item i ON i.id=c.item_id
            WHERE c.author_id=$1 AND i.author_id<>$1 AND EXISTS
               (SELECT 1 FROM comment reply WHERE reply.parent_id=c.id)) AS tombstones";

impl Comment {
    /// Every comment an anonymous visitor sees on the given items, in one
    /// query, whatever the request's site: the items are the caller's.
    ///
    /// The rule the item page's thread follows ([`Self::list_for_item`]):
    /// published, and under a published parent all the way up, so a published
    /// reply to a comment a moderator hid is hidden with it. Ordered as the
    /// thread is, which keeps the static search index stable between builds.
    pub(crate) async fn visible_on(pool: &PgPool, items: &[Uuid]) -> Result<Vec<VisibleText>> {
        sqlx::query_as(
            r#"
    WITH RECURSIVE visible AS (
        SELECT id, item_id, subject, body, ARRAY[created] AS sort_path
        FROM comment
        WHERE item_id = ANY($1) AND parent_id IS NULL AND status = $2
        UNION ALL
        SELECT c.id, c.item_id, c.subject, c.body, v.sort_path || c.created
        FROM comment c
        JOIN visible v ON c.parent_id = v.id
        WHERE c.status = $2
    )
    SELECT item_id, subject, body FROM visible ORDER BY item_id, sort_path
"#,
        )
        .bind(items)
        .bind(CommentStatus::Published.as_i16())
        .fetch_all(pool)
        .await
        .context("failed to query the visible comments of some items")
    }

    /// How many comments of the request's site hold `status`.
    pub(crate) async fn count_by_status(
        pool: &PgPool,
        status: CommentStatus,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM comment WHERE status = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(status.as_i16())
        .fetch_one(pool)
        .await
    }

    /// How many comments `author` has on each of `items`; an item with none
    /// has no entry.
    pub(crate) async fn counts_by_author_on(
        conn: &mut sqlx::PgConnection,
        author: Uuid,
        items: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, i64>> {
        Ok(sqlx::query_as::<_, (Uuid, i64)>(
            "SELECT item_id, count(*) FROM comment
             WHERE author_id = $1 AND item_id = ANY($2) GROUP BY item_id",
        )
        .bind(author)
        .bind(items)
        .fetch_all(conn)
        .await
        .context("failed to count an author's comments on some items")?
        .into_iter()
        .collect())
    }

    /// Give the comments `from` wrote on `items` to `to`.
    pub(crate) async fn give_on(
        conn: &mut sqlx::PgConnection,
        from: Uuid,
        to: Uuid,
        items: &[Uuid],
    ) -> Result<()> {
        sqlx::query("UPDATE comment SET author_id = $2 WHERE author_id = $1 AND item_id = ANY($3)")
            .bind(from)
            .bind(to)
            .bind(items)
            .execute(conn)
            .await
            .context("failed to give an author's comments to another")?;
        Ok(())
    }

    /// Erase what `author` wrote, on every site: a comment with replies stays
    /// as an empty placeholder of `deleted`'s, and the rest go.
    pub(crate) async fn erase_author(
        conn: &mut sqlx::PgConnection,
        author: Uuid,
        deleted: Uuid,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE comment c SET subject=NULL,body='',author_id=$2,tombstone=true
                 WHERE c.author_id=$1 AND EXISTS (SELECT 1 FROM comment reply WHERE reply.parent_id=c.id)",
        )
        .bind(author)
        .bind(deleted)
        .execute(&mut *conn)
        .await
        .context("failed to leave placeholders for an erased account's comments")?;
        sqlx::query("DELETE FROM comment WHERE author_id=$1")
            .bind(author)
            .execute(conn)
            .await
            .context("failed to delete an erased account's comments")?;
        Ok(())
    }

    /// The items whose pages show a vote of `user`: each item voted on, and
    /// the item of each comment voted on (`None` when the comment is gone).
    pub(crate) async fn items_voted_by(
        conn: &mut sqlx::PgConnection,
        user: Uuid,
    ) -> Result<Vec<Option<Uuid>>> {
        sqlx::query_scalar(
            "SELECT DISTINCT CASE v.target_type WHEN 'item' THEN v.target_id ELSE c.item_id END \
             FROM vote v LEFT JOIN comment c ON v.target_type = 'comment' AND c.id = v.target_id \
             WHERE v.user_id = $1",
        )
        .bind(user)
        .fetch_all(conn)
        .await
        .context("failed to read the items an account voted on")
    }

    /// Hold comment `id`'s row (`FOR KEY SHARE`), so that it is not deleted
    /// before the caller commits. `false` when there is none.
    pub(crate) async fn hold(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<bool> {
        let held: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM comment WHERE id = $1 FOR KEY SHARE")
                .bind(id)
                .fetch_optional(conn)
                .await
                .context("failed to hold a comment")?;
        Ok(held.is_some())
    }

    /// The site comment `id` is on, whichever it is.
    pub(crate) async fn site_of(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<Option<Uuid>> {
        sqlx::query_scalar("SELECT tenant_id FROM comment WHERE id = $1")
            .bind(id)
            .fetch_optional(conn)
            .await
            .context("failed to read a comment's site")
    }

    /// Every row of `from`'s, on every site, given to `to`: an account's comments
    /// when the account goes and its writing stays.
    pub(crate) async fn give_all(
        conn: &mut sqlx::PgConnection,
        from: Uuid,
        to: Uuid,
    ) -> Result<()> {
        sqlx::query("UPDATE comment SET author_id = $1 WHERE author_id = $2")
            .bind(to)
            .bind(from)
            .execute(conn)
            .await
            .context("failed to reattribute comment.author_id")?;
        Ok(())
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The door this file is: a statement on the table anywhere else in the
    /// kernel would have to be found again when what is stored changes. The
    /// import and the generator write rows of their own, by design.
    #[test]
    fn the_table_is_named_nowhere_else() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // A keyword a table name follows, then the bare name: not `comment.id`,
        // `comment_thread` or `comments`, and not the prose "update comment"
        // in a log message, which is lower case.
        let names = regex::Regex::new(
            r#"\b(FROM|JOIN|INTO|UPDATE|TABLE|ONLY|USING|REFERENCES|TRUNCATE)\s+(public\.)?"?comment"?([^\w.:-]|$)"#,
        )
        .unwrap();
        for sql in [
            "SELECT 1 FROM comment c",
            "UPDATE\n  comment SET x",
            "LEFT JOIN \"comment\"",
        ] {
            assert!(names.is_match(sql), "{sql}");
        }
        for not in [
            "FROM comment_move",
            "FROM comments",
            "UPDATE item SET comment = 1",
        ] {
            assert!(!names.is_match(not), "{not}");
        }
        // Statements that are test data of the SQL rewriter, not run.
        let allowed = [
            "models/comment.rs",
            "import/",
            "generate.rs",
            "generate/",
            "host/db.rs",
            "host/sql_scope_tests.rs",
        ];
        let mut dirs = vec![src.clone()];
        let mut found = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let name = path
                    .strip_prefix(&src)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if !name.ends_with(".rs") || allowed.iter().any(|a| name.starts_with(a)) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for hit in names.find_iter(&text) {
                    let line = text[..hit.start()].matches('\n').count() + 1;
                    found.push(format!("{name}:{line}: {}", hit.as_str()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "a statement on the comment table belongs in models/comment.rs: {found:#?}"
        );
    }

    /// The stored values are a wire format: existing rows must keep meaning what
    /// they meant, so 0 and 1 are pinned rather than left to declaration order.
    #[test]
    fn the_stored_values_are_stable() {
        assert_eq!(CommentStatus::Unpublished.as_i16(), 0);
        assert_eq!(CommentStatus::Published.as_i16(), 1);
        assert_eq!(CommentStatus::Pending.as_i16(), 2);
        assert_eq!(CommentStatus::Spam.as_i16(), 3);
    }

    #[test]
    fn every_status_round_trips_through_its_stored_value() {
        for status in [
            CommentStatus::Unpublished,
            CommentStatus::Published,
            CommentStatus::Pending,
            CommentStatus::Spam,
        ] {
            assert_eq!(CommentStatus::from_i16(status.as_i16()), Some(status));
        }
    }

    /// A value from a newer version must not be guessed at, and callers treat
    /// `None` as not visible.
    #[test]
    fn an_unknown_stored_value_is_not_a_status() {
        for value in [-1, 4, 99] {
            assert_eq!(CommentStatus::from_i16(value), None, "value {value}");
        }
    }

    #[test]
    fn only_published_is_visible() {
        assert!(CommentStatus::Published.is_visible());
        for hidden in [
            CommentStatus::Unpublished,
            CommentStatus::Pending,
            CommentStatus::Spam,
        ] {
            assert!(!hidden.is_visible(), "{hidden:?} must not be visible");
        }
    }

    /// Only pending is a queue: an unpublished comment was decided on, and spam
    /// was too.
    #[test]
    fn only_pending_awaits_review() {
        assert!(CommentStatus::Pending.awaits_review());
        for decided in [
            CommentStatus::Unpublished,
            CommentStatus::Published,
            CommentStatus::Spam,
        ] {
            assert!(!decided.awaits_review(), "{decided:?}");
        }
    }

    /// A site that publishes immediately is unaffected by the ladder: it cannot
    /// hold a comment that the site would have published.
    #[test]
    fn the_ladder_cannot_hold_a_comment_on_an_open_site() {
        for approved in [0, 100] {
            assert_eq!(
                CommentStatus::for_new_comment(CommentStatus::Published, false, approved, Some(3)),
                CommentStatus::Published
            );
        }
    }

    /// A new account waits for classification. This is the case the ladder exists
    /// to distinguish.
    #[test]
    fn a_new_account_waits_in_the_queue() {
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, false, 0, Some(3)),
            CommentStatus::Pending
        );
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, false, 2, Some(3)),
            CommentStatus::Pending,
            "one short of the threshold is still short"
        );
    }

    /// An account that has been read by a human enough times skips the wait.
    #[test]
    fn an_established_account_skips_the_queue() {
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, false, 3, Some(3)),
            CommentStatus::Published,
            "the threshold is inclusive"
        );
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, false, 50, Some(3)),
            CommentStatus::Published
        );
    }

    /// With the ladder off, only the explicit permission excuses anyone.
    #[test]
    fn a_disabled_ladder_grants_nothing() {
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, false, 1000, None),
            CommentStatus::Pending
        );
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, true, 0, None),
            CommentStatus::Published,
            "the permission still works with the ladder off"
        );
    }

    /// The explicit grant does not depend on any history.
    #[test]
    fn the_skip_permission_does_not_need_a_history() {
        assert_eq!(
            CommentStatus::for_new_comment(CommentStatus::Pending, true, 0, Some(3)),
            CommentStatus::Published
        );
    }

    /// The ladder only promotes out of pending; it never moves a comment into a
    /// non-visible status.
    #[test]
    fn the_ladder_only_ever_promotes() {
        for site_default in [
            CommentStatus::Published,
            CommentStatus::Unpublished,
            CommentStatus::Spam,
        ] {
            assert_eq!(
                CommentStatus::for_new_comment(site_default, false, 100, Some(3)),
                site_default,
                "{site_default:?} is not a review queue, so the ladder must not touch it"
            );
        }
    }

    /// The admin list used to label status 0 "Pending", which is what a
    /// moderator calls a comment awaiting review rather than one they hid.
    #[test]
    fn unpublished_and_pending_have_distinct_labels() {
        assert_eq!(CommentStatus::Unpublished.label(), "Unpublished");
        assert_eq!(CommentStatus::Pending.label(), "Pending review");
    }

    /// No subject submitted at all.
    #[test]
    fn no_subject_normalizes_to_none() {
        assert_eq!(normalize_subject(None), None);
    }

    /// Empty and whitespace-only are the same as no subject: a template that
    /// tested for an empty string rather than `None` would print an empty
    /// heading.
    #[test]
    fn an_empty_or_whitespace_only_subject_normalizes_to_none() {
        for input in ["", "   ", "\t\n"] {
            assert_eq!(normalize_subject(Some(input)), None, "{input:?}");
        }
    }

    /// Leading and trailing whitespace is trimmed; interior whitespace is not.
    #[test]
    fn a_subject_is_trimmed_but_not_otherwise_touched() {
        assert_eq!(
            normalize_subject(Some("  Breaking   News  ")),
            Some("Breaking   News".to_string())
        );
    }

    /// A subject or a body, either will do; neither is refused, and whitespace
    /// is nothing.
    #[test]
    fn a_comment_needs_a_subject_or_a_body() {
        assert_eq!(require_subject_or_body(Some("Subject"), ""), Ok(()));
        assert_eq!(require_subject_or_body(None, "Body"), Ok(()));
        assert_eq!(require_subject_or_body(Some("Subject"), "Body"), Ok(()));
        assert_eq!(require_subject_or_body(None, ""), Err(NoSubjectOrBody));
        assert_eq!(
            require_subject_or_body(Some("  "), " \n\t "),
            Err(NoSubjectOrBody)
        );
        assert_eq!(
            NoSubjectOrBody.to_string(),
            "a comment needs a subject or a body"
        );
    }

    /// The limit counts characters, not bytes, so a 255-character subject
    /// made entirely of multi-byte characters is not wrongly refused.
    #[test]
    fn the_length_limit_is_exactly_two_hundred_fifty_five_characters() {
        let exactly_at_limit = "é".repeat(255);
        assert!(!subject_too_long(&exactly_at_limit));
        let one_over = "é".repeat(256);
        assert!(subject_too_long(&one_over));
    }
}
