//! `trovato domain rewrite-links`: links to the old domain stored in content (B392).
//!
//! After a domain move the kernel builds every link it makes from the new
//! `SITE_URL`, but an editor's absolute links to the old origin sit in stored
//! text. This finds them, counts them per table and column, and with `apply`
//! rewrites them in one transaction. An item's change is a new revision with
//! the log message `Domain move: <old> to <new>`; every other row is updated in
//! place. That gives a translator nothing to do, so a translation that was up to
//! date with its original gets a version that says it is of the new one, even
//! when its own text did not hold the address. A draft that waits beside published
//! words is rewritten too and goes on waiting; when only the draft holds the
//! address, only the draft gets a version. Plugin owned tables are left alone,
//! except `redirect` (the redirects plugin's table, whose destinations are links by
//! nature), which is touched only where it exists.
//!
//! A link matches when it starts with `http://` or `https://`, then the old
//! host (any letter case) and the host ends there: `https://old.example` does
//! not match `https://old.example.org`, `https://old.example-shop.test` or
//! `https://old.example:8443`.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::content::ItemService;
use crate::content::file_refs::load_item_field_definitions;
use crate::content::translation::changed_words;

/// Examples kept per table and column.
pub const MAX_EXAMPLES: usize = 10;

/// One stored text and the queries that count, show and rewrite it. `$1` is
/// the match pattern ([`pattern_for`] the kind of text), `$2` the replacement.
struct Target {
    table: &'static str,
    column: &'static str,
    /// What the queries match against.
    text: Text,
    /// Only where the table exists (a plugin's table).
    optional: bool,
    count: &'static str,
    /// The texts to cut an example out of (`text`), `$2` of them at most.
    examples: &'static str,
    update: &'static str,
}

/// Every stored text, besides item fields, that can hold a link. A menu link's
/// address is one of its fields.
const TARGETS: &[Target] = &[
    Target {
        table: "comment",
        column: "body",
        text: Text::Json,
        optional: false,
        count: crate::models::comment::LINK_COUNT_SQL,
        examples: crate::models::comment::LINK_EXAMPLES_SQL,
        update: crate::models::comment::LINK_UPDATE_SQL,
    },
    Target {
        table: "site_config",
        column: "value",
        text: Text::Json,
        optional: false,
        count: "SELECT COUNT(*) FROM site_config WHERE value::text ~* $1",
        examples: "SELECT value::text AS text FROM site_config WHERE value::text ~* $1 ORDER BY key LIMIT $2",
        update: "UPDATE site_config SET value = regexp_replace(value::text, $1, $2, 'gi')::jsonb WHERE value::text ~* $1",
    },
    Target {
        table: "redirect",
        column: "destination",
        text: Text::Plain,
        optional: true,
        count: "SELECT COUNT(*) FROM redirect WHERE destination ~* $1",
        examples: "SELECT destination AS text FROM redirect WHERE destination ~* $1 ORDER BY id LIMIT $2",
        update: "UPDATE redirect SET destination = regexp_replace(destination, $1, $2, 'gi') WHERE destination ~* $1",
    },
];

/// Items are rewritten as a new revision, so they have their own queries.
/// A comment has its own; `/*WORDS*/` leaves it out of these, and `/*DRAFT*/` is
/// whether a draft that waits beside the item holds the address ([`item_sql`]).
const ITEM_COUNT: &str =
    "SELECT COUNT(*) FROM item WHERE /*WORDS*/ AND (fields::text ~* $1 OR /*DRAFT*/)";
/// The draft's text where the item's own does not hold the address.
const ITEM_EXAMPLES: &str = "SELECT CASE WHEN fields::text ~* $1 THEN fields::text \
            ELSE (SELECT d.fields::text FROM item_revision d WHERE d.id = /*LATEST*/) END AS text \
     FROM item WHERE /*WORDS*/ AND (fields::text ~* $1 OR /*DRAFT*/) ORDER BY id LIMIT $2";
/// Locked, so no editor commits between an item's revision and its update, every
/// original before the first translation (`stage::hosted`).
const ITEM_IDS: &str = "SELECT id FROM item WHERE /*WORDS*/ AND kind <> 8 \
     AND (fields::text ~* $1 OR /*DRAFT*/) ORDER BY id FOR UPDATE";
/// The translations that hold the address, and those of the items `$2`, which
/// are held.
const TRANSLATION_IDS: &str = "SELECT id FROM item \
     WHERE kind = 8 AND (fields::text ~* $1 OR /*DRAFT*/ OR host_id = ANY($2)) \
     ORDER BY id FOR UPDATE";
/// What holds the address of the rows `$2`. Asked once they are held: a draft
/// can be published while the statement that holds them waits.
const HELD: &str = "SELECT id, CASE WHEN kind = 8 THEN host_id END AS host_id, \
     fields::text ~* $1 AS \"row\", /*DRAFT*/ AS draft \
     FROM item WHERE id = ANY($2) ORDER BY id";
const ITEM_REVISION: &str = "INSERT INTO item_revision \
     (id, item_id, author_id, title, status, fields, created, log, moderation_state, tenant_id, retention_days, \
      ai_generated, source_revision_id) \
     SELECT $3, i.id, COALESCE(r.author_id, i.author_id), i.title, i.status, \
            regexp_replace(i.fields::text, $1, $2, 'gi')::jsonb, GREATEST($4, r.created + 1), $5, \
            r.moderation_state, i.tenant_id, i.retention_days, \
            r.ai_generated, COALESCE($7, r.source_revision_id) \
     FROM item i LEFT JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $6";
/// A draft that waits beside the item's current version, written again after it
/// with its links rewritten: it goes on waiting. Both are dated after the version
/// they are made of, since the newest is the one that waits.
const DRAFT_REVISION: &str = "INSERT INTO item_revision \
     (id, item_id, author_id, title, status, fields, created, log, moderation_state, tenant_id, retention_days, \
      ai_generated, source_revision_id) \
     SELECT $3, item_id, author_id, title, status, \
            regexp_replace(fields::text, $1, $2, 'gi')::jsonb, GREATEST($4, created + 1), $5, \
            moderation_state, tenant_id, retention_days, \
            ai_generated, source_revision_id \
     FROM item_revision WHERE id = $6";
const ITEM_UPDATE: &str = "UPDATE item SET fields = regexp_replace(fields::text, $1, $2, 'gi')::jsonb, \
     current_revision_id = $3, changed = COALESCE($4, changed) WHERE id = $5 RETURNING fields";

/// An item before it is rewritten, as its translations are compared with it.
#[derive(sqlx::FromRow)]
struct Original {
    #[sqlx(rename = "type")]
    item_type: String,
    title: String,
    fields: Value,
    current_revision_id: Option<Uuid>,
}

/// An item that is held, and what of it holds the address.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
struct Held {
    id: Uuid,
    /// The original of a translation.
    host_id: Option<Uuid>,
    /// Its row, which readers have.
    row: bool,
    /// A draft that waits beside it.
    draft: bool,
}

/// The rewrite of one origin into another.
struct Rewrite<'a> {
    pattern: &'a str,
    replacement: &'a str,
    log: &'a str,
    now: i64,
}

impl Rewrite<'_> {
    /// The draft that waits beside item `id`.
    async fn waiting(&self, tx: &mut sqlx::PgConnection, id: Uuid) -> Result<Option<Uuid>> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT r.id FROM item i JOIN item_revision r ON r.id = {} \
             WHERE i.id = $1 AND r.id <> i.current_revision_id",
            crate::models::item::latest_version_sql("i.id")
        )))
        .bind(id)
        .fetch_optional(tx)
        .await
        .with_context(|| format!("failed to look for a draft of item {id}"))
    }

    /// Write `draft`, a version of item `id`, again after the latest one with its
    /// links rewritten.
    async fn again(&self, tx: &mut sqlx::PgConnection, id: Uuid, draft: Uuid) -> Result<()> {
        sqlx::query(DRAFT_REVISION)
            .bind(self.pattern)
            .bind(self.replacement)
            .bind(Uuid::now_v7())
            .bind(self.now)
            .bind(self.log)
            .bind(draft)
            .execute(tx)
            .await
            .with_context(|| format!("failed to rewrite the draft of item {id}"))?;
        Ok(())
    }

    /// Rewrite what holds the address of `held` and nothing else of it.
    async fn alone(&self, tx: &mut sqlx::PgConnection, held: Held) -> Result<()> {
        if held.row {
            self.item(tx, held.id, None, true).await?;
        } else if held.draft
            && let Some(draft) = self.waiting(tx, held.id).await?
        {
            self.again(tx, held.id, draft).await?;
        }
        Ok(())
    }

    /// Give item `id` a version with its links rewritten; the version, and its
    /// fields. A translation's says it was made from `source`, or from what the
    /// one before it says. Words without the address are as old as they were. A
    /// draft that waits beside them is rewritten too, and still waits.
    async fn item(
        &self,
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        source: Option<Uuid>,
        holds: bool,
    ) -> Result<(Uuid, Value)> {
        let draft = self.waiting(tx, id).await?;
        let revision = Uuid::now_v7();
        sqlx::query(ITEM_REVISION)
            .bind(self.pattern)
            .bind(self.replacement)
            .bind(revision)
            .bind(self.now)
            .bind(self.log)
            .bind(id)
            .bind(source)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to add a revision to item {id}"))?;
        let fields = sqlx::query_scalar(ITEM_UPDATE)
            .bind(self.pattern)
            .bind(self.replacement)
            .bind(revision)
            .bind(holds.then_some(self.now))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .with_context(|| format!("failed to rewrite item {id}"))?;
        if let Some(draft) = draft {
            self.again(tx, id, draft).await?;
        }
        Ok((revision, fields))
    }

    /// Rewrite item `id`, whose row holds the address, and its `translations`.
    /// One that was up to date with the item is so after it, by a version of its
    /// own where the item's new text would say otherwise; one that was behind is
    /// behind the version it was.
    async fn with_translations(
        &self,
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        translations: &[Held],
    ) -> Result<()> {
        if translations.is_empty() {
            self.item(tx, id, None, true).await?;
            return Ok(());
        }
        let was: Original = sqlx::query_as(
            "SELECT type, title, fields, current_revision_id FROM item WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .with_context(|| format!("failed to read item {id}"))?;
        let definitions = load_item_field_definitions(tx, id, &was.item_type).await?;
        let (revision, fields) = self.item(tx, id, None, true).await?;
        let reworded = !changed_words(&definitions, &was.fields, &fields).is_empty();
        for held in translations {
            if !held.row && !reworded {
                self.alone(tx, *held).await?;
                continue;
            }
            let source: Option<Uuid> = sqlx::query_scalar(
                "SELECT r.source_revision_id FROM item i \
                 JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
            )
            .bind(held.id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            let fits = source.is_some()
                && (source == was.current_revision_id
                    || !ItemService::original_changed(
                        tx,
                        id,
                        source,
                        (&was.title, &was.fields),
                        &definitions,
                    )
                    .await?);
            if fits || held.row {
                self.item(tx, held.id, fits.then_some(revision), held.row)
                    .await?;
            } else {
                self.alone(tx, *held).await?;
            }
        }
        Ok(())
    }
}

/// One of the item statements above, for every item but the comments: a
/// translation holds links too.
fn item_sql(sql: &str) -> sqlx::AssertSqlSafe<String> {
    const DRAFT: &str = "EXISTS (SELECT 1 FROM item_revision d WHERE d.id = /*LATEST*/ \
         AND d.id <> item.current_revision_id AND d.fields::text ~* $1)";
    let sql = sql
        .replace("/*WORDS*/", crate::content::kind::not_comment_predicate())
        .replace("/*DRAFT*/", DRAFT)
        .replace(
            "/*LATEST*/",
            &crate::models::item::latest_version_sql("item.id"),
        );
    sqlx::AssertSqlSafe(sql)
}

/// What one table and column holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetReport {
    /// The table.
    pub table: &'static str,
    /// The column.
    pub column: &'static str,
    /// Rows containing the old origin.
    pub rows: usize,
    /// Up to [`MAX_EXAMPLES`] snippets around a match.
    pub examples: Vec<String>,
}

/// The survey of a move, and whether it was applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteReport {
    /// The old origin, as given.
    pub from: String,
    /// The new origin, as given.
    pub to: String,
    /// Whether the rows were rewritten.
    pub applied: bool,
    /// One entry per table and column, counted before any rewrite.
    pub targets: Vec<TargetReport>,
}

impl RewriteReport {
    /// Rows containing the old origin, all targets.
    pub fn total_rows(&self) -> usize {
        self.targets.iter().map(|t| t.rows).sum()
    }

    /// The report as the command prints it.
    pub fn render(&self) -> String {
        let mut out = format!(
            "Links to {} (http:// and https://) -> {}\n",
            self.from, self.to
        );
        for t in &self.targets {
            out.push_str(&format!("{}.{}: {} rows\n", t.table, t.column, t.rows));
            for e in &t.examples {
                out.push_str(&format!("    ...{}...\n", printable(e)));
            }
        }
        if self.applied {
            out.push_str(&format!("Rewrote {} rows.\n", self.total_rows()));
        } else {
            out.push_str(&format!(
                "{} rows would change. Nothing was changed; add --apply to rewrite them.\n",
                self.total_rows()
            ));
        }
        out
    }
}

/// A stored snippet as safe to print: every control character (a carriage
/// return, an escape sequence) becomes a space.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// An origin as `scheme://host[:port]`, no path.
///
/// # Errors
///
/// Anything that is not an `http://` or `https://` origin.
pub fn parse_origin(raw: &str) -> Result<String> {
    let url = url::Url::parse(raw.trim()).with_context(|| format!("'{raw}' is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("'{raw}' must start with http:// or https://");
    }
    if url.host_str().is_none()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("'{raw}' must be an origin: scheme and host only, no path");
    }
    Ok(url.origin().ascii_serialization())
}

fn regex_escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if !c.is_ascii_alphanumeric() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// What a text is stored as, which says how what stands before a link reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    /// A column of its own.
    Plain,
    /// A JSON value as Postgres writes it (`fields::text`), where a line break
    /// is a backslash and the letter `n`.
    Json,
}

/// What may not stand before a link: a character of a longer scheme.
const NO_SCHEME_BEFORE: &str = "(?<![A-Za-z0-9+.-])";
/// In JSON text, an escaped control character that ends just before the link. It
/// is matched with the link, and put back by the replacement (`\1`): a look back
/// at more than one character makes PostgreSQL read the text from its start again
/// for every link.
/// The letter of `\n` is no part of a word when the backslashes before it are
/// odd in number; after an even number, which are backslashes of the text, it is
/// one.
const ESCAPE_BEFORE: &str = r"((?<!\\)(?:\\\\)*\\(?:[nrtbf]|u00[01][0-9A-Fa-f]))";

/// The Postgres pattern for the old origin in `text`: not inside another scheme, either
/// scheme (just its own when only the scheme changes), the host, its default
/// port when it names none, and a
/// host boundary (no more host characters, no `.label`, no port unless the
/// origin names one, no `@` after it).
pub fn pattern_for(from: &str, to: &str, text: Text) -> Result<String> {
    let (from_scheme, from_rest) = split_origin(&parse_origin(from)?)?;
    let (_, to_rest) = split_origin(&parse_origin(to)?)?;
    // The same host on both sides is a change of scheme alone; matching the
    // target's own scheme too would rewrite its links again on every run.
    let schemes = if from_rest == to_rest {
        from_scheme
    } else {
        "https?".to_string()
    };
    // An origin without a port also names the scheme's default port.
    let port = if from_rest.contains(':') {
        ""
    } else {
        "(?::(?:80|443))?"
    };
    let boundary = if from_rest.contains(':') {
        "(?![A-Za-z0-9_@-]|\\.[A-Za-z0-9-])"
    } else {
        "(?![A-Za-z0-9_@-]|\\.[A-Za-z0-9-]|:[0-9])"
    };
    let before = match text {
        Text::Plain => NO_SCHEME_BEFORE.to_string(),
        Text::Json => format!("(?:{ESCAPE_BEFORE}|{NO_SCHEME_BEFORE})"),
    };
    Ok(format!(
        "{before}{schemes}://{}{port}{boundary}",
        regex_escape(&from_rest)
    ))
}

fn split_origin(origin: &str) -> Result<(String, String)> {
    origin
        .split_once("://")
        .map(|(s, r)| (s.to_string(), r.to_string()))
        .context("origin has no scheme")
}

/// The replacement for a match in `text` ([`pattern_for`]), escaped for
/// `regexp_replace`: `to`, after what was matched before the link.
fn replacement_for(to: &str, text: Text) -> Result<String> {
    let to = parse_origin(to)?.replace('\\', "\\\\").replace('&', "\\&");
    Ok(match text {
        Text::Plain => to,
        Text::Json => format!("\\1{to}"),
    })
}

/// The log message of an item's revision.
pub fn log_message(from: &str, to: &str) -> String {
    format!("Domain move: {from} to {to}")
}

/// The statement that shows the first link in each of the texts `sql` selects,
/// with thirty characters before it and forty after. Each is cut out of its text:
/// matching them with the link tries every place before it.
fn cut_around(sql: &str) -> String {
    format!(
        "SELECT substr(text, first, after - first + 40) \
         FROM (SELECT row_number() OVER () AS n, text FROM ({sql}) kept) found \
         CROSS JOIN LATERAL (SELECT regexp_instr(text, $1, 1, 1, 1, 'i') AS after, \
             GREATEST(1, regexp_instr(text, $1, 1, 1, 0, 'i') - 30, \
                      regexp_instr(text, $1, 1, 1, 1, 'i', 1) - 30) AS first OFFSET 0) link \
         ORDER BY n"
    )
}

/// Up to [`MAX_EXAMPLES`] snippets; none to fetch when nothing matched.
async fn fetch_examples(
    tx: &mut sqlx::PgConnection,
    sql: impl sqlx::SqlSafeStr,
    pattern: &str,
    rows: i64,
) -> Result<Vec<String>> {
    if rows == 0 {
        return Ok(Vec::new());
    }
    let found: Vec<Option<String>> = sqlx::query_scalar(sql)
        .bind(pattern)
        .bind(i64::try_from(MAX_EXAMPLES).unwrap_or(10))
        .fetch_all(tx)
        .await?;
    Ok(found.into_iter().flatten().collect())
}

/// Count, and with `apply` rewrite, the links to `from` stored in content.
///
/// One transaction: a dry run is read only; an apply commits all or nothing.
///
/// # Errors
///
/// A bad origin, both origins equal, or a database error (nothing is changed).
pub async fn run(pool: &PgPool, from: &str, to: &str, apply: bool) -> Result<RewriteReport> {
    let from = parse_origin(from)?;
    let to = parse_origin(to)?;
    if from.eq_ignore_ascii_case(&to) {
        bail!("--from and --to are the same origin; nothing to rewrite");
    }
    let pattern = pattern_for(&from, &to, Text::Json)?;
    let plain = pattern_for(&from, &to, Text::Plain)?;
    let of = |t: &Target| match t.text {
        Text::Json => &pattern,
        Text::Plain => &plain,
    };
    let replacement = replacement_for(&to, Text::Json)?;
    let plain_replacement = replacement_for(&to, Text::Plain)?;

    let mut tx = pool.begin().await.context("failed to start the rewrite")?;
    if !apply {
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await
            .context("failed to start a read only transaction")?;
    }
    let mut targets = Vec::new();

    // A menu link is an item, rewritten with the others, and has a line of its own.
    for (table, column, of) in [
        (
            "item",
            "fields (new revision)",
            format!(
                "{} AND kind <> 7",
                crate::content::kind::not_comment_predicate()
            ),
        ),
        ("menu_link", "path (new revision)", "kind = 7".to_string()),
    ] {
        let reported = |sql: &str| item_sql(&sql.replace("/*WORDS*/", &of));
        let rows: i64 = sqlx::query_scalar(reported(ITEM_COUNT))
            .bind(&pattern)
            .fetch_one(&mut *tx)
            .await?;
        let examples = reported(&cut_around(ITEM_EXAMPLES));
        let examples = fetch_examples(&mut tx, examples, &pattern, rows).await?;
        targets.push(TargetReport {
            table,
            column,
            rows: usize::try_from(rows).unwrap_or(0),
            examples,
        });
    }

    for t in TARGETS {
        if t.optional {
            let exists: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
                .bind(t.table)
                .fetch_one(&mut *tx)
                .await?;
            if exists.is_none() {
                continue;
            }
        }
        let rows: i64 = sqlx::query_scalar(t.count)
            .bind(of(t))
            .fetch_one(&mut *tx)
            .await
            .with_context(|| format!("failed to count {}.{}", t.table, t.column))?;
        let examples = fetch_examples(
            &mut tx,
            sqlx::AssertSqlSafe(cut_around(t.examples)),
            of(t),
            rows,
        )
        .await?;
        targets.push(TargetReport {
            table: t.table,
            column: t.column,
            rows: usize::try_from(rows).unwrap_or(0),
            examples,
        });
    }

    if apply {
        let log = log_message(&from, &to);
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        )
        .unwrap_or(0);
        let ids: Vec<Uuid> = sqlx::query_scalar(item_sql(ITEM_IDS))
            .bind(&pattern)
            .fetch_all(&mut *tx)
            .await?;
        let languages: Vec<Uuid> = sqlx::query_scalar(item_sql(TRANSLATION_IDS))
            .bind(&pattern)
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?;
        let mut originals: Vec<Held> = Vec::new();
        let mut translations: HashMap<Uuid, Vec<Held>> = HashMap::new();
        for held in sqlx::query_as::<_, Held>(item_sql(HELD))
            .bind(&pattern)
            .bind([ids, languages].concat())
            .fetch_all(&mut *tx)
            .await?
        {
            match held.host_id {
                Some(original) => translations.entry(original).or_default().push(held),
                None => originals.push(held),
            }
        }
        let rewrite = Rewrite {
            pattern: &pattern,
            replacement: &replacement,
            log: &log,
            now,
        };
        for held in originals {
            if held.row {
                let of = translations.remove(&held.id).unwrap_or_default();
                rewrite.with_translations(&mut tx, held.id, &of).await?;
            } else {
                rewrite.alone(&mut tx, held).await?;
            }
        }
        // Those whose item does not hold the address, which stays as it is.
        for held in translations.into_values().flatten() {
            rewrite.alone(&mut tx, held).await?;
        }
        for t in TARGETS {
            if !targets.iter().any(|r| r.table == t.table) {
                continue;
            }
            sqlx::query(t.update)
                .bind(of(t))
                .bind(match t.text {
                    Text::Json => &replacement,
                    Text::Plain => &plain_replacement,
                })
                .execute(&mut *tx)
                .await
                .with_context(|| format!("failed to rewrite {}.{}", t.table, t.column))?;
        }
        tx.commit().await.context("failed to commit the rewrite")?;
    } else {
        tx.rollback().await.ok();
    }

    Ok(RewriteReport {
        from,
        to,
        applied: apply,
        targets,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests
mod tests {
    use super::*;

    #[test]
    fn origins_are_validated() {
        assert_eq!(
            parse_origin("https://Old.Example/").unwrap(),
            "https://old.example"
        );
        assert_eq!(
            parse_origin("http://a.test:8080").unwrap(),
            "http://a.test:8080"
        );
        assert!(parse_origin("old.example").is_err());
        assert!(parse_origin("https://old.example/blog").is_err());
        assert!(parse_origin("ftp://old.example").is_err());
    }

    #[test]
    fn pattern_names_both_schemes_and_a_boundary() {
        let p = pattern_for("https://old.example", "https://new.example", Text::Plain).unwrap();
        assert!(p.contains("https?://old\\.example"), "{p}");
        assert!(p.contains(":[0-9]"), "{p}");
        let with_port = pattern_for(
            "https://old.example:8443",
            "https://new.example",
            Text::Plain,
        )
        .unwrap();
        assert!(!with_port.contains(":[0-9]"), "{with_port}");
    }

    /// What is looked for before a link is one character, which costs nothing to
    /// look at. For a longer one PostgreSQL reads the text from its start, again
    /// for each link of it: the time is the square of the text's length.
    #[test]
    fn a_pattern_looks_back_one_character_at_most() {
        let one = |behind: &str| -> bool {
            let behind = behind.trim_start_matches(['!', '=']);
            match behind.strip_prefix('[') {
                Some(class) => class
                    .split_once(']')
                    .is_some_and(|(_, r)| r.starts_with(')')),
                None => behind.strip_prefix('\\').and_then(|r| r.get(1..2)) == Some(")"),
            }
        };
        for text in [Text::Plain, Text::Json] {
            let p = pattern_for("https://old.example", "https://new.example", text).unwrap();
            let looks: Vec<&str> = p.split("(?<").skip(1).collect();
            assert!(!looks.is_empty() && looks.iter().all(|b| one(b)), "{p}");
        }
        // Nor is the text before a link part of what is looked for.
        for sql in TARGETS.iter().map(|t| t.examples).chain([ITEM_EXAMPLES]) {
            assert!(!sql.contains(".{0,"), "{sql}");
        }
    }

    #[test]
    fn a_scheme_only_move_matches_just_the_old_scheme() {
        let p = pattern_for("http://old.example", "https://old.example", Text::Json).unwrap();
        assert!(p.contains("http://old") && !p.contains("https?"), "{p}");
    }

    #[test]
    fn snippets_print_without_control_characters() {
        assert_eq!(printable("a\r\x1b[31m\nb"), "a  [31m b");
    }
}
