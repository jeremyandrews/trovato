//! Comments on content items: their statuses and settings, and the statements
//! on them the rest of the kernel needs. A comment is an item of kind
//! `comment` ([`crate::content::comment_kind`], which writes them and reads a
//! thread).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::content::comment_kind::{COLUMNS, CommentItem, Row, Visible};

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
/// the rules of the comment type — so this layer trusts what it is given, the same way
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

/// The most characters a subject holds, as an item's title does: what the
/// comment forms' field says. The save's own rules refuse a longer one.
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

impl Comment {
    /// Its status; `None` for a stored value this build does not know.
    pub fn status(&self) -> Option<CommentStatus> {
        CommentStatus::from_i16(self.status)
    }

    /// The comments of a page's statement, as stored.
    async fn fetch(
        query: sqlx::query::QueryAs<'_, sqlx::Postgres, Row, sqlx::postgres::PgArguments>,
        pool: &PgPool,
        what: &'static str,
    ) -> Result<Vec<Self>> {
        let rows = query.fetch_all(pool).await.context(what)?;
        Ok(rows
            .into_iter()
            .map(|r| CommentItem::from(r).comment)
            .collect())
    }

    /// Find a comment by ID.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn find_by_id<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        id: Uuid,
    ) -> Result<Option<Self>> {
        // Another site's comment does not exist in this request's site.
        let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM item r WHERE r.id = $1 AND r.kind = 1 \
             AND r.host_id IS NOT NULL AND r.thread IS NOT NULL{}",
            crate::tenant_scope::sql_filter("r.tenant_id")
        )))
        .bind(id)
        .fetch_optional(executor)
        .await
        .context("failed to fetch comment by id")?;
        Ok(row.map(|r| CommentItem::from(r).comment))
    }

    /// Every comment an author wrote, newest first.
    ///
    /// Every status, including unpublished and spam: this is the author's own
    /// writing, and a data export that quietly omitted what a moderator hid would
    /// not be a copy of their data.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn list_by_author(pool: &PgPool, author_id: Uuid) -> Result<Vec<Self>> {
        let sql = format!(
            "SELECT {COLUMNS} FROM item r WHERE r.author_id = $1 AND r.kind = 1 \
             AND r.host_id IS NOT NULL AND r.thread IS NOT NULL{} \
             ORDER BY r.created DESC, r.id DESC",
            crate::tenant_scope::sql_filter("r.tenant_id")
        );
        Self::fetch(
            sqlx::query_as(AssertSqlSafe(sql)).bind(author_id),
            pool,
            "failed to list comments by author",
        )
        .await
    }

    /// How many published comments an author has, counted no further than
    /// `enough`.
    ///
    /// The trust ladder's input. Counts published only: a pending, hidden or spam
    /// comment is not evidence of anything, which is what stops a spammer from
    /// earning trust by posting into the queue.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn approved_count_for_author(
        pool: &PgPool,
        author_id: Uuid,
        enough: i64,
    ) -> Result<i64> {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM (SELECT 1 FROM item WHERE author_id = $1 AND kind = 1 \
             AND status = $2{} LIMIT $3) approved",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(author_id)
        .bind(CommentStatus::Published.as_i16())
        .bind(enough)
        .fetch_one(pool)
        .await
        .context("failed to count approved comments for author")
    }

    /// One page of the admin comment listing, and how many comments match, up
    /// to [`MODERATION_ROWS`].
    ///
    /// `status` narrows to one [`CommentStatus`]; `like` is an `ILIKE`
    /// pattern matched against the subject, the body and the author's name.
    /// Both are bound as parameters. `order_by` must come from the listing's
    /// own list of sortable columns (see `routes::admin_list`), never from
    /// the request; it may name the comment as `c` and its author as `u`.
    ///
    /// Two statements, neither an `OFFSET` nor a count of every comment: the
    /// ids of the first [`MODERATION_ROWS`] matches in order, which are the
    /// total and the page, and then the page's rows by id.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn admin_page(
        pool: &PgPool,
        status: Option<i16>,
        like: Option<&str>,
        order_by: &str,
        limit: usize,
        page: usize,
    ) -> Result<(Vec<CommentItem>, i64)> {
        // Each filter is a term of its own, so an unfiltered list reads the
        // index of its order and stops.
        let mut conditions = crate::tenant_scope::sql_filter("c.tenant_id").to_string();
        let mut n = 0;
        if status.is_some() {
            n += 1;
            conditions.push_str(&format!(" AND c.status = ${n}"));
        }
        if like.is_some() {
            n += 1;
            conditions.push_str(&format!(
                " AND (c.title ILIKE ${n} OR c.fields->'body'->>'value' ILIKE ${n} \
                 OR u.name ILIKE ${n})"
            ));
        }
        // Ties: newest first, then the id; a sort by `c.created` needs only
        // the id after it.
        let ties = if order_by == "c.created ASC" {
            "c.id ASC"
        } else if order_by.starts_with("c.created ") {
            "c.id DESC"
        } else {
            "c.created DESC, c.id DESC"
        };
        // The account is read only when the filter or the order names it.
        let author = if like.is_some() || order_by.contains("u.") {
            " LEFT JOIN users u ON u.id = c.author_id"
        } else {
            ""
        };
        let ids_sql = format!(
            "SELECT c.id FROM item c{author} WHERE c.kind = 1 AND c.host_id IS NOT NULL{conditions} \
             ORDER BY {order_by}, {ties} LIMIT {MODERATION_ROWS}"
        );
        let mut ids = sqlx::query_scalar::<_, Uuid>(AssertSqlSafe(ids_sql));
        if let Some(s) = status {
            ids = ids.bind(s);
        }
        if let Some(l) = like {
            ids = ids.bind(l);
        }
        let ids = ids
            .fetch_all(pool)
            .await
            .context("failed to list the admin comment page")?;
        let total = i64::try_from(ids.len()).unwrap_or(i64::MAX);
        let shown: Vec<Uuid> = ids
            .into_iter()
            .skip(page.saturating_sub(1).saturating_mul(limit))
            .take(limit)
            .collect();
        if shown.is_empty() {
            return Ok((Vec::new(), total));
        }
        let sql = format!(
            "SELECT {COLUMNS} FROM unnest($1::uuid[]) WITH ORDINALITY AS shown(id, at) \
             JOIN item r ON r.id = shown.id AND r.kind = 1 ORDER BY shown.at"
        );
        let comments: Vec<Row> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(shown)
            .fetch_all(pool)
            .await
            .context("failed to read the admin comment page")?;
        Ok((comments.into_iter().map(CommentItem::from).collect(), total))
    }
}

/// How many comments the moderation list sorts and pages through: 200 pages.
/// Past them a filter finds a comment.
pub const MODERATION_ROWS: usize = 10_000;

// ---------------------------------------------------------------------------
// The statements of the rest of the kernel
// ---------------------------------------------------------------------------
//
// Everything below is a statement on comment items that another part of the
// kernel needs: an erasure, an export, the static search index. They live here
// so that this file and `content::comment_kind` are the places that know how a
// comment is stored; `the_old_table_is_named_nowhere` holds the rest of the
// kernel to it. A fragment (`*_SQL`) is a condition a larger statement of the
// caller's holds.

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

/// Whether account `$1` wrote a comment on the item row named `i`.
pub(crate) const WROTE_ON_ITEM_SQL: &str = "EXISTS (SELECT 1 FROM item c WHERE c.host_id = i.id \
     AND c.kind = 1 AND c.author_id = $1)";

/// Whether the row of `vote` is on a comment of site `$2`.
pub(crate) const VOTE_IS_ON_SITE_SQL: &str = "EXISTS (SELECT 1 FROM item c \
     WHERE vote.target_type='comment' AND c.id=vote.target_id AND c.kind=1 AND c.tenant_id=$2)";

/// The comments of account `$1`, on site `$2` or on every site when it is
/// NULL, as the account's data export reads them: one JSON object a row, with
/// everything in the fields its type adds, none where what is stored is no object.
/// The export gives of those only what the account may see ([`EXPORT_FIELDS_SQL`]).
pub(crate) const EXPORT_SQL: &str = "SELECT to_jsonb(entry) FROM (SELECT id,tenant_id,type,host_id AS item_id,(fields->>'parent')::uuid AS parent_id,NULLIF(title,'') AS subject,COALESCE(fields->'body'->>'value','') AS body,COALESCE(fields->'body'->>'format','filtered_html') AS body_format,NULLIF(CASE WHEN jsonb_typeof(fields)='object' THEN fields-'{body,parent,tombstone}'::text[] END,'{}'::jsonb) AS fields,CASE status WHEN 0 THEN 'Unpublished' WHEN 1 THEN 'Published' WHEN 2 THEN 'Pending review' WHEN 3 THEN 'Spam' ELSE 'unknown ('||status||')' END AS status,created,changed FROM item WHERE author_id=$1 AND kind=1 AND host_id IS NOT NULL AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY created DESC,id) entry";

/// The names the comments of [`EXPORT_SQL`] hold something under beside a
/// comment's own fields: one row for each site and type.
pub(crate) const EXPORT_FIELDS_SQL: &str = "SELECT tenant_id, type, array_agg(DISTINCT name) \
     FROM item, LATERAL jsonb_object_keys(CASE WHEN jsonb_typeof(fields)='object' \
       THEN fields - '{body,parent,tombstone}'::text[] ELSE '{}'::jsonb END) AS name \
     WHERE author_id=$1 AND kind=1 AND host_id IS NOT NULL AND ($2::uuid IS NULL OR tenant_id=$2) \
     GROUP BY tenant_id, type";

/// The items the links in the fields `$4` of the comments of [`EXPORT_SQL`]
/// name, each once, of those on site `$2` and of type `$3`.
pub(crate) const EXPORT_LINKS_SQL: &str = "SELECT DISTINCT link->>'target_item' \
     FROM item, unnest($4::text[]) AS name, LATERAL jsonb_path_query(fields->name, 'lax $[*]') AS link \
     WHERE author_id=$1 AND kind=1 AND host_id IS NOT NULL AND tenant_id=$2 AND type=$3 \
       AND link->>'target_item' IS NOT NULL";

/// How many comments hold a link matching `$1`, for a domain move.
pub(crate) const LINK_COUNT_SQL: &str =
    "SELECT COUNT(*) FROM item WHERE kind = 1 AND fields::text ~* $1";

/// The text of `$2` comments that hold a link matching `$1`, for an example of each.
pub(crate) const LINK_EXAMPLES_SQL: &str = "SELECT fields::text AS text FROM item WHERE kind = 1 AND fields::text ~* $1 ORDER BY id LIMIT $2";

/// Rewrite every link matching `$1` in a comment to `$2`, each as a new
/// revision of its comment. `changed` stays: no reader saw an edit.
pub(crate) const LINK_UPDATE_SQL: &str = "WITH hit AS MATERIALIZED ( \
       SELECT id, gen_random_uuid() AS revision, \
              regexp_replace(fields::text, $1, $2, 'gi')::jsonb AS fields \
       FROM item WHERE kind = 1 AND fields::text ~* $1 FOR UPDATE \
     ), kept AS ( \
       INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, tenant_id) \
       SELECT h.revision, i.id, COALESCE(r.author_id, i.author_id), i.title, i.status, h.fields, \
              extract(epoch FROM now())::bigint, 'Links rewritten', i.tenant_id \
       FROM hit h JOIN item i ON i.id = h.id LEFT JOIN item_revision r ON r.id = i.current_revision_id \
     ) \
     UPDATE item SET fields = h.fields, current_revision_id = h.revision FROM hit h WHERE item.id = h.id";

/// Whether the comment row named `c` has a reply.
const HAS_REPLY_SQL: &str = "EXISTS (SELECT 1 FROM item reply WHERE reply.host_id = c.host_id \
     AND reply.kind = 1 AND reply.thread > c.thread AND reply.thread < c.thread || '/')";

/// What deleting an account does to comments, as columns of one row: how many
/// it wrote, how many others wrote on its items, and how many of its own must
/// stay as placeholders for the replies to them. `$1` is the account.
pub(crate) fn erasure_impact_sql() -> String {
    format!(
        "(SELECT count(*) FROM item WHERE author_id=$1 AND kind=1) AS comments,
           (SELECT count(*) FROM item c JOIN item i ON i.id=c.host_id
            WHERE i.author_id=$1 AND c.kind=1 AND c.author_id<>$1) AS other_comments,
           (SELECT count(*) FROM item c JOIN item i ON i.id=c.host_id
            WHERE c.author_id=$1 AND c.kind=1 AND i.author_id<>$1
              AND {HAS_REPLY_SQL}) AS tombstones"
    )
}

impl Comment {
    /// Every comment an anonymous visitor sees on the given items, in one
    /// query, whatever the request's site: the items are the caller's.
    ///
    /// The rule the item page's thread follows
    /// ([`crate::content::comment_kind::read_thread`]): published, and under
    /// a published parent all the way up, so a published reply to a comment a
    /// moderator hid is hidden with it. In thread order, which keeps the
    /// static search index stable between builds.
    pub(crate) async fn visible_on(pool: &PgPool, items: &[Uuid]) -> Result<Vec<VisibleText>> {
        #[derive(sqlx::FromRow)]
        struct Placed {
            thread: String,
            status: i16,
            #[sqlx(flatten)]
            text: VisibleText,
        }
        let rows: Vec<Placed> = sqlx::query_as(
            "SELECT host_id AS item_id, thread, status, NULLIF(title, '') AS subject, \
             COALESCE(fields->'body'->>'value', '') AS body FROM item \
             WHERE host_id = ANY($1) AND kind = 1 AND thread IS NOT NULL \
             ORDER BY host_id, thread",
        )
        .bind(items)
        .fetch_all(pool)
        .await
        .context("failed to query the visible comments of some items")?;
        let mut on = None;
        let mut seen = Visible::default();
        let mut visible = Vec::new();
        for row in rows {
            if on != Some(row.text.item_id) {
                on = Some(row.text.item_id);
                seen = Visible::default();
            }
            if seen.add(row.thread, row.status) {
                visible.push(row.text);
            }
        }
        Ok(visible)
    }

    /// How many comments of the request's site hold `status`.
    pub(crate) async fn count_by_status(
        pool: &PgPool,
        status: CommentStatus,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM item WHERE kind = 1 AND status = $1{}",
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
            "SELECT host_id, count(*) FROM item
             WHERE author_id = $1 AND kind = 1 AND host_id = ANY($2) GROUP BY host_id",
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
        sqlx::query(
            "UPDATE item SET author_id = $2 \
             WHERE author_id = $1 AND kind = 1 AND host_id = ANY($3)",
        )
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
    ///
    /// The earlier revisions of a placeholder go too, whoever wrote them: they
    /// hold what is being erased. It has one revision after this, empty.
    ///
    /// The caller holds the counts of every item the account commented on
    /// (`comment_kind::hold_hosts_of_author`) and counts them again.
    pub(crate) async fn erase_author(
        conn: &mut sqlx::PgConnection,
        author: Uuid,
        deleted: Uuid,
    ) -> Result<()> {
        // The body's format stays; what it formatted does not.
        let kept: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
            "UPDATE item c SET title='', author_id=$2, current_revision_id=NULL, \
                 fields=jsonb_build_object('tombstone', true, 'body', jsonb_build_object( \
                     'value', '', 'format', COALESCE(c.fields->'body'->>'format', 'filtered_html'))) \
                 || CASE WHEN c.fields ? 'parent' \
                    THEN jsonb_build_object('parent', c.fields->'parent') ELSE '{{}}'::jsonb END \
             WHERE c.author_id=$1 AND c.kind=1 AND {HAS_REPLY_SQL} RETURNING c.id"
        )))
        .bind(author)
        .bind(deleted)
        .fetch_all(&mut *conn)
        .await
        .context("failed to leave placeholders for an erased account's comments")?;
        if !kept.is_empty() {
            sqlx::query("DELETE FROM item_revision WHERE item_id = ANY($1)")
                .bind(&kept)
                .execute(&mut *conn)
                .await
                .context("failed to delete the revisions of erased comments")?;
            sqlx::query(
                "WITH made AS ( \
                     INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                                created, log, tenant_id) \
                     SELECT gen_random_uuid(), id, author_id, title, status, fields, \
                            extract(epoch FROM now())::bigint, 'Erased', tenant_id \
                     FROM item WHERE id = ANY($1) RETURNING id, item_id) \
                 UPDATE item i SET current_revision_id = made.id FROM made \
                 WHERE i.id = made.item_id",
            )
            .bind(&kept)
            .execute(&mut *conn)
            .await
            .context("failed to write the revision of erased comments")?;
            // The media an erased comment showed is no longer shown by it.
            crate::content::references::rewrite(conn, &kept, false, false).await?;
            // Nor does it hold a value no other comment may have.
            sqlx::query("DELETE FROM item_unique WHERE item_id = ANY($1)")
                .bind(&kept)
                .execute(&mut *conn)
                .await
                .context("failed to release what erased comments held alone")?;
        }
        sqlx::query("DELETE FROM item WHERE author_id=$1 AND kind=1")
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
            "SELECT DISTINCT CASE v.target_type WHEN 'item' THEN v.target_id ELSE c.host_id END \
             FROM vote v LEFT JOIN item c \
             ON v.target_type = 'comment' AND c.id = v.target_id AND c.kind = 1 \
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
            sqlx::query_scalar("SELECT 1 FROM item WHERE id = $1 AND kind = 1 FOR KEY SHARE")
                .bind(id)
                .fetch_optional(conn)
                .await
                .context("failed to hold a comment")?;
        Ok(held.is_some())
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// `comment` is a view for what a site and a plugin read, which refuses
    /// every write. The kernel reads and writes the items: a statement of its
    /// own that names the view is one the move missed.
    #[test]
    fn the_old_table_is_named_nowhere() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // A keyword a table name follows, then the bare name: not `comment.id`,
        // `comment_thread` or `comments`, and not the prose "update comment"
        // in a log message, which is lower case.
        let names = regex::Regex::new(
            r#"\b(FROM|JOIN|INTO|UPDATE|TABLE|ONLY|USING|REFERENCES|TRUNCATE)[\s\\]+(public\.)?"?comment"?([^\w.:-]|$)"#,
        )
        .unwrap();
        for sql in [
            "SELECT 1 FROM comment c",
            "UPDATE\n  comment SET x",
            "FROM \\\n  comment c",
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
        let allowed = ["models/comment.rs", "host/db.rs", "host/sql_scope_tests.rs"];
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
            "comments are items; these name the old table: {found:#?}"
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
}
