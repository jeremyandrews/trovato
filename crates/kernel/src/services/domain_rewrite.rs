//! `trovato domain rewrite-links`: links to the old domain stored in content (B392).
//!
//! After a domain move the kernel builds every link it makes from the new
//! `SITE_URL`, but an editor's absolute links to the old origin sit in stored
//! text. This finds them, counts them per table and column, and with `apply`
//! rewrites them in one transaction. An item's change is a new revision with
//! the log message `Domain move: <old> to <new>`; every other row is updated in
//! place. That gives a translator nothing to do, so a translation that was up to
//! date with its original gets a version that says it is of the new one, even
//! when its own text did not hold the address. Plugin owned tables are left
//! alone, except `redirect` (the redirects plugin's table, whose destinations are
//! links by nature), which is touched only where it exists.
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
/// the match pattern, `$2` the replacement.
struct Target {
    table: &'static str,
    column: &'static str,
    /// Only where the table exists (a plugin's table).
    optional: bool,
    count: &'static str,
    examples: &'static str,
    update: &'static str,
}

/// Every stored text, besides item fields, that can hold a link.
const TARGETS: &[Target] = &[
    Target {
        table: "comment",
        column: "body",
        optional: false,
        count: crate::models::comment::LINK_COUNT_SQL,
        examples: crate::models::comment::LINK_EXAMPLES_SQL,
        update: crate::models::comment::LINK_UPDATE_SQL,
    },
    Target {
        table: "menu_link",
        column: "path",
        optional: false,
        count: "SELECT COUNT(*) FROM menu_link WHERE path ~* $1",
        examples: "SELECT substring(path FROM '(?i)(.{0,30}' || $1 || '.{0,40})') FROM menu_link WHERE path ~* $1 ORDER BY id LIMIT $2",
        update: "UPDATE menu_link SET path = regexp_replace(path, $1, $2, 'gi') WHERE path ~* $1",
    },
    Target {
        table: "tile",
        column: "config",
        optional: false,
        count: "SELECT COUNT(*) FROM tile WHERE config::text ~* $1",
        examples: "SELECT substring(config::text FROM '(?i)(.{0,30}' || $1 || '.{0,40})') FROM tile WHERE config::text ~* $1 ORDER BY id LIMIT $2",
        update: "UPDATE tile SET config = regexp_replace(config::text, $1, $2, 'gi')::jsonb WHERE config::text ~* $1",
    },
    Target {
        table: "site_config",
        column: "value",
        optional: false,
        count: "SELECT COUNT(*) FROM site_config WHERE value::text ~* $1",
        examples: "SELECT substring(value::text FROM '(?i)(.{0,30}' || $1 || '.{0,40})') FROM site_config WHERE value::text ~* $1 ORDER BY key LIMIT $2",
        update: "UPDATE site_config SET value = regexp_replace(value::text, $1, $2, 'gi')::jsonb WHERE value::text ~* $1",
    },
    Target {
        table: "redirect",
        column: "destination",
        optional: true,
        count: "SELECT COUNT(*) FROM redirect WHERE destination ~* $1",
        examples: "SELECT substring(destination FROM '(?i)(.{0,30}' || $1 || '.{0,40})') FROM redirect WHERE destination ~* $1 ORDER BY id LIMIT $2",
        update: "UPDATE redirect SET destination = regexp_replace(destination, $1, $2, 'gi') WHERE destination ~* $1",
    },
];

/// Items are rewritten as a new revision, so they have their own queries.
/// A comment has its own; `/*WORDS*/` leaves it out of these ([`item_sql`]).
const ITEM_COUNT: &str = "SELECT COUNT(*) FROM item WHERE /*WORDS*/ AND fields::text ~* $1";
const ITEM_EXAMPLES: &str = "SELECT substring(fields::text FROM '(?i)(.{0,30}' || $1 || '.{0,40})') FROM item WHERE /*WORDS*/ AND fields::text ~* $1 ORDER BY id LIMIT $2";
/// Locked, so no editor commits between an item's revision and its update, every
/// original before the first translation (`stage::hosted`).
const ITEM_IDS: &str = "SELECT id FROM item WHERE /*WORDS*/ AND kind <> 8 AND fields::text ~* $1 \
     ORDER BY id FOR UPDATE";
/// The translations that hold the address, and those of the items `$2`, which
/// are held: with the item and whether they hold it.
const TRANSLATION_IDS: &str = "SELECT id, host_id, fields::text ~* $1 FROM item \
     WHERE kind = 8 AND (fields::text ~* $1 OR host_id = ANY($2)) ORDER BY id FOR UPDATE";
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

/// The rewrite of one origin into another.
struct Rewrite<'a> {
    pattern: &'a str,
    replacement: &'a str,
    log: &'a str,
    now: i64,
}

impl Rewrite<'_> {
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
        let draft: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT r.id FROM item i JOIN item_revision r ON r.id = {} \
             WHERE i.id = $1 AND r.id <> i.current_revision_id",
            crate::models::item::latest_version_sql("i.id")
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .with_context(|| format!("failed to look for a draft of item {id}"))?;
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
            sqlx::query(DRAFT_REVISION)
                .bind(self.pattern)
                .bind(self.replacement)
                .bind(Uuid::now_v7())
                .bind(self.now)
                .bind(self.log)
                .bind(draft)
                .execute(tx)
                .await
                .with_context(|| format!("failed to keep the draft of item {id}"))?;
        }
        Ok((revision, fields))
    }

    /// Rewrite item `id` and its `translations`, each with whether it holds the
    /// address. One that was up to date with the item is so after it, by a
    /// version of its own where the item's new text would say otherwise; one
    /// that was behind is behind the version it was.
    async fn with_translations(
        &self,
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        translations: &[(Uuid, bool)],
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
        for (translation, holds) in translations {
            if !holds && !reworded {
                continue;
            }
            let source: Option<Uuid> = sqlx::query_scalar(
                "SELECT r.source_revision_id FROM item i \
                 JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
            )
            .bind(translation)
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
            if fits || *holds {
                self.item(tx, *translation, fits.then_some(revision), *holds)
                    .await?;
            }
        }
        Ok(())
    }
}

/// One of the item statements above, for every item but the comments: a
/// translation holds links too.
fn item_sql(sql: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(sql.replace("/*WORDS*/", crate::content::kind::not_comment_predicate()))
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

/// The Postgres pattern for the old origin: not inside another scheme, either
/// scheme (just its own when only the scheme changes), the host, its default
/// port when it names none, and a
/// host boundary (no more host characters, no `.label`, no port unless the
/// origin names one, no `@` after it).
pub fn pattern_for(from: &str, to: &str) -> Result<String> {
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
        "(:(80|443))?"
    };
    let boundary = if from_rest.contains(':') {
        "(?![A-Za-z0-9_@-]|\\.[A-Za-z0-9-])"
    } else {
        "(?![A-Za-z0-9_@-]|\\.[A-Za-z0-9-]|:[0-9])"
    };
    Ok(format!(
        "(?<![A-Za-z0-9+.-]){schemes}://{}{port}{boundary}",
        regex_escape(&from_rest)
    ))
}

fn split_origin(origin: &str) -> Result<(String, String)> {
    origin
        .split_once("://")
        .map(|(s, r)| (s.to_string(), r.to_string()))
        .context("origin has no scheme")
}

/// The replacement text for `to`, escaped for `regexp_replace`.
fn replacement_for(to: &str) -> Result<String> {
    Ok(parse_origin(to)?.replace('\\', "\\\\").replace('&', "\\&"))
}

/// The log message of an item's revision.
pub fn log_message(from: &str, to: &str) -> String {
    format!("Domain move: {from} to {to}")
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
    let pattern = pattern_for(&from, &to)?;
    let replacement = replacement_for(&to)?;

    let mut tx = pool.begin().await.context("failed to start the rewrite")?;
    if !apply {
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await
            .context("failed to start a read only transaction")?;
    }
    let mut targets = Vec::new();

    let rows: i64 = sqlx::query_scalar(item_sql(ITEM_COUNT))
        .bind(&pattern)
        .fetch_one(&mut *tx)
        .await?;
    let examples = fetch_examples(&mut tx, item_sql(ITEM_EXAMPLES), &pattern, rows).await?;
    targets.push(TargetReport {
        table: "item",
        column: "fields (new revision)",
        rows: usize::try_from(rows).unwrap_or(0),
        examples,
    });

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
            .bind(&pattern)
            .fetch_one(&mut *tx)
            .await
            .with_context(|| format!("failed to count {}.{}", t.table, t.column))?;
        let examples = fetch_examples(&mut tx, t.examples, &pattern, rows).await?;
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
        let mut translations: HashMap<Uuid, Vec<(Uuid, bool)>> = HashMap::new();
        for (id, original, holds) in sqlx::query_as::<_, (Uuid, Uuid, bool)>(TRANSLATION_IDS)
            .bind(&pattern)
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?
        {
            translations.entry(original).or_default().push((id, holds));
        }
        let rewrite = Rewrite {
            pattern: &pattern,
            replacement: &replacement,
            log: &log,
            now,
        };
        for id in ids {
            let of = translations.remove(&id).unwrap_or_default();
            rewrite.with_translations(&mut tx, id, &of).await?;
        }
        // Those whose item does not hold the address, which stays as it is.
        for (id, _) in translations.into_values().flatten() {
            rewrite.item(&mut tx, id, None, true).await?;
        }
        for t in TARGETS {
            if !targets.iter().any(|r| r.table == t.table) {
                continue;
            }
            sqlx::query(t.update)
                .bind(&pattern)
                .bind(&replacement)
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
        let p = pattern_for("https://old.example", "https://new.example").unwrap();
        assert!(p.contains("https?://old\\.example"), "{p}");
        assert!(p.contains(":[0-9]"), "{p}");
        let with_port = pattern_for("https://old.example:8443", "https://new.example").unwrap();
        assert!(!with_port.contains(":[0-9]"), "{with_port}");
    }

    #[test]
    fn a_scheme_only_move_matches_just_the_old_scheme() {
        let p = pattern_for("http://old.example", "https://old.example").unwrap();
        assert!(p.contains("http://old") && !p.contains("https?"), "{p}");
    }

    #[test]
    fn snippets_print_without_control_characters() {
        assert_eq!(printable("a\r\x1b[31m\nb"), "a  [31m b");
    }
}
