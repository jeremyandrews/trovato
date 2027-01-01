//! An item and its comments, searched together (BG11 part 11).
//!
//! An item's `search_vector` holds its own words. A comment has one of its own, which
//! the database writes (`comment_entry_write`, in `migrations/`): the words everybody
//! who may read the comment is shown, and none unless a visitor of the item sees it. So
//! a comment's write touches one comment, and it is the search that puts the two
//! together, piece by piece:
//!
//! - a **piece** of a query is one word (the start of a word) or one quoted phrase. An
//!   item has it when its own vector or the entry of one of its comments does, so the
//!   words of a query may be spread over an item and its comments, and a phrase is
//!   whole in one of them;
//! - an excluded piece leaves out the items that have it;
//! - the pieces of a group, between one `or` and the next, are all asked for;
//! - a piece of nothing but words too common to index asks for nothing.
//!
//! What leaves the comments of an item out of search (its own comment setting, its
//! type's, the type's search switches) is read by the search and not by the entries, so
//! changing one of them writes no comment.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::access::sql::text_literal;

/// What of the comments a search may read for its viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentsRead {
    /// Every entry, but for the words of the fields a plugin hides from the viewer: the
    /// names of those, by comment type. (A limit of the site is in no entry.)
    Without(BTreeMap<String, Vec<String>>),
    /// None: what the viewer may not see is not known.
    Nothing,
}

impl Default for CommentsRead {
    fn default() -> Self {
        Self::Without(BTreeMap::new())
    }
}

/// A word or a phrase of a query, by its place in [`Query::texts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    at: usize,
    excluded: bool,
}

/// A query in pieces, as it was typed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Query {
    /// `to_tsquery` text: the whole query, each piece without its exclusion, and last
    /// all pieces asked for, either of them.
    texts: Vec<String>,
    groups: Vec<Vec<Piece>>,
}

impl Query {
    /// The query `whole`, and its `groups` of pieces, each `to_tsquery` text and whether
    /// it is excluded.
    pub(crate) fn new(whole: String, groups: Vec<Vec<(String, bool)>>) -> Self {
        let mut texts = vec![whole];
        let mut wanted = Vec::new();
        let groups = groups
            .into_iter()
            .map(|pieces| {
                pieces
                    .into_iter()
                    .map(|(text, excluded)| {
                        if !excluded {
                            wanted.push(format!("({text})"));
                        }
                        texts.push(text);
                        Piece {
                            at: texts.len() - 1,
                            excluded,
                        }
                    })
                    .collect()
            })
            .collect();
        texts.push(wanted.join(" | "));
        Self { texts, groups }
    }

    /// The query with every piece, on a site that leaves no comment out: for a test that
    /// reads the text alone.
    #[cfg(test)]
    pub(crate) fn unread(self) -> Asked {
        Asked {
            texts: self.texts,
            groups: self.groups,
            ..Asked::default()
        }
    }

    /// Ask the database which pieces hold a word it indexes, and which types' comments
    /// are not searched: of the request's site, or of every site (`every_site`).
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub(crate) async fn read(self, pool: &PgPool, every_site: bool) -> Result<Asked> {
        let site = if every_site {
            String::new()
        } else {
            crate::tenant_scope::sql_filter("s.id")
        };
        let (nodes, sites, types, wholly): (Vec<i32>, Vec<Uuid>, Vec<String>, Vec<bool>) =
            sqlx::query_as(
                // The site's id is the only value in the text, printed from a Uuid.
                AssertSqlSafe(format!(
                    "WITH left_out AS ( \
                         SELECT s.id, t.type, \
                                t.settings->'search'->'include' = 'false' \
                                  OR t.settings->'search'->'comments' = 'false' \
                                  OR t.settings->>'has_page' = 'false' AS wholly \
                         FROM tenant s CROSS JOIN LATERAL item_types_of(s.id) t \
                         WHERE t.kind = 'content'{site} \
                           AND (t.settings->'search'->'include' = 'false' \
                                OR t.settings->'search'->'comments' = 'false' \
                                OR t.settings->>'has_page' = 'false' \
                                OR t.settings->>'comment_mode' = 'hidden')) \
                     SELECT ARRAY(SELECT numnode(to_tsquery('english', p.words)) \
                                  FROM unnest($1::text[]) WITH ORDINALITY p(words, n) ORDER BY p.n), \
                            ARRAY(SELECT id FROM left_out ORDER BY id, type), \
                            ARRAY(SELECT type FROM left_out ORDER BY id, type), \
                            ARRAY(SELECT wholly IS TRUE FROM left_out ORDER BY id, type)"
                )),
            )
            .bind(&self.texts)
            .fetch_one(pool)
            .await
            .context("failed to read what a search asks for")?;
        let (mut unsearched, mut hidden) = (Vec::new(), Vec::new());
        for ((site, item_type), wholly) in sites.into_iter().zip(types).zip(wholly) {
            let pair = format!("('{site}'::uuid, {})", text_literal(&item_type));
            if wholly { &mut unsearched } else { &mut hidden }.push(pair);
        }
        let mut groups = self.groups;
        for pieces in &mut groups {
            pieces.retain(|piece| nodes.get(piece.at).is_some_and(|n| *n > 0));
        }
        groups.retain(|pieces| !pieces.is_empty());
        Ok(Asked {
            texts: self.texts,
            groups,
            unsearched: unsearched.join(", "),
            hidden: hidden.join(", "),
            site: if every_site {
                None
            } else {
                crate::tenant_scope::tenant()
            },
        })
    }
}

/// A query as the database reads it: what [`Query::read`] gives.
#[derive(Debug, Clone, Default)]
pub(crate) struct Asked {
    texts: Vec<String>,
    /// The pieces that ask for something, and the groups that have one.
    groups: Vec<Vec<Piece>>,
    /// `(site, type)` of the types whose items are searched without their comments, and
    /// of those that hide them unless the item says otherwise, as SQL.
    unsearched: String,
    hidden: String,
    /// The site whose comments are read; each site's with `None`.
    site: Option<Uuid>,
}

/// Which rows of `item` a search finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finds {
    /// Content alone.
    Content,
    /// Items of other kinds beside it, comments among them, each by its own words.
    EveryKind,
}

impl Asked {
    /// What each place of the query's texts is bound to, in their order.
    pub(crate) fn texts(&self) -> &[String] {
        &self.texts
    }

    /// Whether the query held no word that can be searched for.
    pub(crate) fn asks_nothing(&self) -> bool {
        self.groups.is_empty()
    }

    /// The place of the text every wanted piece is in, for a rank.
    pub(crate) fn any_wanted(&self) -> usize {
        self.texts.len().saturating_sub(1)
    }

    /// That `item`, a row of the statement this is put into, is found by the query
    /// (the module's rule). `tsquery` writes the query of a place in [`Self::texts`];
    /// every other value in the text is the kernel's own, or escaped.
    pub(crate) fn sql(
        &self,
        finds: Finds,
        comments: &CommentsRead,
        tsquery: &dyn Fn(usize) -> String,
    ) -> String {
        let group = |row: &str, pieces: &[Piece]| {
            pieces
                .iter()
                .map(|piece| self.piece(row, *piece, finds, comments, tsquery))
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        match self.groups.as_slice() {
            [] => "FALSE".to_string(),
            [pieces] => group("item", pieces),
            // Each group on its own, so that each is found by the indexes.
            groups => {
                let found: Vec<String> = groups
                    .iter()
                    .map(|pieces| {
                        format!(
                            "SELECT g.id FROM item g WHERE {}{} AND {}",
                            own_kinds("g", finds, true),
                            self.on_site("g"),
                            group("g", pieces)
                        )
                    })
                    .collect();
                format!("item.id IN ({})", found.join(" UNION ALL "))
            }
        }
    }

    /// That `row` or one of its comments has `piece`, or that none of them does.
    fn piece(
        &self,
        row: &str,
        piece: Piece,
        finds: Finds,
        comments: &CommentsRead,
        tsquery: &dyn Fn(usize) -> String,
    ) -> String {
        let words = tsquery(piece.at);
        let own = format!("{row}.search_vector @@ {words}");
        let Some(said) = comment_has(comments, &words) else {
            return if piece.excluded {
                format!("NOT ({own})")
            } else {
                own
            };
        };
        let (shown, site) = (self.comments_are_searched(row), self.on_site("c"));
        if piece.excluded {
            return format!(
                "NOT ({own}) AND NOT EXISTS (SELECT 1 FROM item c \
                 WHERE c.host_id = {row}.id{site} AND {said} AND {shown})"
            );
        }
        let of_comments = match finds {
            Finds::Content => String::new(),
            Finds::EveryKind => {
                format!(" UNION ALL SELECT c.id FROM item c WHERE {said}{site}")
            }
        };
        // The two halves are read by an index of their own each, which no `OR` is. What
        // the second finds of an item whose comments are not searched goes again.
        format!(
            "{row}.id IN (SELECT e.id FROM item e \
                 WHERE {kinds}{of_site} AND e.search_vector @@ {words} \
                 UNION ALL SELECT c.host_id FROM item c WHERE {said}{site}{of_comments}) \
             AND ({shown} OR {own})",
            kinds = own_kinds("e", finds, false),
            of_site = self.on_site("e"),
        )
    }

    /// That the comments of `row` are searched: its own comment setting and its type's
    /// show them, and the type is in search with its comments.
    fn comments_are_searched(&self, row: &str) -> String {
        let pair = format!("({row}.tenant_id, {row}.type)");
        let mut shown = format!("({row}.comment_mode IS DISTINCT FROM 'hidden'");
        if !self.unsearched.is_empty() {
            shown += &format!(" AND {pair} NOT IN ({})", self.unsearched);
        }
        if !self.hidden.is_empty() {
            shown += &format!(
                " AND (COALESCE({row}.comment_mode, '') IN ('open', 'closed') \
                 OR {pair} NOT IN ({}))",
                self.hidden
            );
        }
        shown + ")"
    }

    /// ` AND` that `row` is of the site searched.
    fn on_site(&self, row: &str) -> String {
        self.site
            .map(|site| format!(" AND {row}.tenant_id = '{site}'::uuid"))
            .unwrap_or_default()
    }
}

/// The rows of `alias` a search finds, by literals the indexes' own conditions are
/// proved by; without the comments, whose index is another, unless `comments`. What hangs
/// on no other item is neither a comment nor a translation.
fn own_kinds(alias: &str, finds: Finds, comments: bool) -> String {
    match finds {
        Finds::Content => format!("{alias}.kind = 0"),
        Finds::EveryKind if comments => format!("{alias}.kind <> 8"),
        Finds::EveryKind => format!("{alias}.host_id IS NULL"),
    }
}

/// That the comment `c` is seen by a visitor and its entry has `words`; `None` when no
/// comment is read.
///
/// A reply whose entry waits to be made again, since a comment above it was hidden or
/// shown, is left out until it is. Of a comment with fields a plugin hides from the
/// viewer, its words without them have to have it too.
fn comment_has(comments: &CommentsRead, words: &str) -> Option<String> {
    let CommentsRead::Without(hidden) = comments else {
        return None;
    };
    let mut said = format!(
        "c.kind = 1 AND c.status = 1 AND c.search_vector @@ {words} \
         AND NOT EXISTS (SELECT 1 FROM comment_search_pending p WHERE p.host_id = c.host_id \
                         AND c.thread > p.thread AND c.thread < p.thread || '/')"
    );
    let hiding: Vec<(String, String)> = hidden
        .iter()
        .filter(|(_, fields)| !fields.is_empty())
        .map(|(comment_type, fields)| {
            let names: Vec<String> = fields.iter().map(|f| text_literal(f)).collect();
            (text_literal(comment_type), names.join(", "))
        })
        .collect();
    if !hiding.is_empty() {
        let types: Vec<&str> = hiding.iter().map(|(name, _)| name.as_str()).collect();
        let without: String = hiding
            .iter()
            .map(|(name, fields)| format!(" WHEN {name} THEN ARRAY[{fields}]::text[]"))
            .collect();
        said += &format!(
            " AND (c.type NOT IN ({}) OR comment_entry_words(c.tenant_id, c.type, c.title, \
             c.fields, CASE c.type{without} END) @@ {words})",
            types.join(", ")
        );
    }
    Some(said)
}

/// The names of the fields of a comment type that an entry reads another way under
/// `after` than under `before`, its settings: one that is there in one of them alone, of
/// another kind, with other labels or another limit.
fn read_otherwise(before: &serde_json::Value, after: &serde_json::Value) -> Vec<String> {
    let fields = |settings: &serde_json::Value| -> BTreeMap<String, serde_json::Value> {
        let defs = settings.get("fields").and_then(|f| f.as_array());
        defs.into_iter()
            .flatten()
            .filter_map(|def| {
                let name = def.get("field_name")?.as_str()?.to_string();
                let of = |path: &str| def.pointer(path).cloned();
                let read = serde_json::json!([
                    of("/field_type"),
                    of("/settings/allowed_values"),
                    of("/settings/access/view"),
                    of("/settings/system"),
                ]);
                Some((name, read))
            })
            .collect()
    };
    let (before, after) = (fields(before), fields(after));
    let mut names: Vec<String> = before
        .iter()
        .filter(|(name, read)| after.get(*name) != Some(*read))
        .chain(after.iter().filter(|(name, _)| !before.contains_key(*name)))
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

/// Make the entries of the comments of `site` again that hold a value in a field of
/// their type `before`, now `after`, which an entry reads another way. In the
/// transaction that changes the type, so that no search finds a comment by what is
/// hidden since. How many; none of another kind of item.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn fields_changed(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    before: &crate::models::item_type::ItemType,
    after: &crate::models::item_type::ItemType,
) -> Result<u64> {
    if after.kind != crate::content::kind::COMMENT_KIND {
        return Ok(0);
    }
    let names = read_otherwise(&before.settings, &after.settings);
    if names.is_empty() {
        return Ok(0);
    }
    let written = sqlx::query(
        // Whatever is written into an entry, the database writes what it is.
        "UPDATE item SET search_vector = ''::tsvector WHERE id IN ( \
             SELECT id FROM item WHERE kind = 1 AND tenant_id = $1 AND type = $2 AND status = 1 \
             AND fields ?| $3 ORDER BY host_id, thread FOR NO KEY UPDATE)",
    )
    .bind(site)
    .bind(&after.type_name)
    .bind(names)
    .execute(conn)
    .await
    .context("failed to make the search entries of comments again")?;
    Ok(written.rows_affected())
}

/// How many replies one statement makes the entries of again, as the database does in a
/// write (`comment_entries_below`).
const BATCH: i32 = 10_000;

/// Make the entries that wait, a batch in each transaction, until none do or another
/// server is at it. How many comments that were.
///
/// # Errors
///
/// The statement's failure. What was done stays done.
pub(crate) async fn catch_up(pool: &PgPool) -> Result<i64> {
    let mut total = 0;
    loop {
        let done: Option<i64> = sqlx::query_scalar("SELECT comment_entries_catch_up($1)")
            .bind(BATCH)
            .fetch_one(pool)
            .await
            .context("failed to make the search entries of replies again")?;
        let Some(done) = done else {
            return Ok(total);
        };
        total += done;
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn asked(groups: Vec<Vec<(&str, bool)>>) -> Asked {
        let groups = groups
            .into_iter()
            .map(|g| g.into_iter().map(|(t, e)| (t.to_string(), e)).collect())
            .collect();
        Query::new("whole".to_string(), groups).unread()
    }

    fn sql(asked: &Asked, finds: Finds, comments: &CommentsRead) -> String {
        asked.sql(finds, comments, &|at| format!("q{at}"))
    }

    #[test]
    fn the_texts_are_the_whole_each_piece_and_all_wanted() {
        let asked = asked(vec![
            vec![("a", false), ("b <-> c", true)],
            vec![("d", false)],
        ]);
        assert_eq!(asked.texts(), ["whole", "a", "b <-> c", "d", "(a) | (d)"]);
        assert_eq!(asked.any_wanted(), 4);
        assert!(!asked.asks_nothing());
    }

    /// The kind is a literal in every part, so that each part is read by its index.
    #[test]
    fn a_piece_is_looked_for_in_the_items_and_in_the_comments() {
        let one = asked(vec![vec![("a", false)]]);
        let found = sql(&one, Finds::Content, &CommentsRead::default());
        for part in [
            "item.id IN (SELECT e.id FROM item e WHERE e.kind = 0 AND e.search_vector @@ q1",
            "UNION ALL SELECT c.host_id FROM item c WHERE c.kind = 1 AND c.status = 1 \
             AND c.search_vector @@ q1",
            "AND (((item.comment_mode IS DISTINCT FROM 'hidden') OR item.search_vector @@ q1))",
        ] {
            let bare = part.replace("(((", "((").replace("q1))", "q1)");
            assert!(found.contains(&bare), "{bare}\nin {found}");
        }
        let every = sql(&one, Finds::EveryKind, &CommentsRead::default());
        assert!(every.contains("e.host_id IS NULL"), "{every}");
        assert!(
            every.contains("UNION ALL SELECT c.id FROM item c"),
            "{every}"
        );
    }

    #[test]
    fn without_comments_only_the_items_own_words_are_asked() {
        let both = asked(vec![vec![("a", false), ("b", true)]]);
        assert_eq!(
            sql(&both, Finds::Content, &CommentsRead::Nothing),
            "item.search_vector @@ q1 AND NOT (item.search_vector @@ q2)"
        );
        assert_eq!(
            sql(&asked(vec![]), Finds::Content, &CommentsRead::default()),
            "FALSE"
        );
    }

    /// What is in the text besides the kernel's own words is escaped.
    #[test]
    fn a_name_cannot_leave_its_literal() {
        let hidden = BTreeMap::from([("o'dd".to_string(), vec!["fi'eld".to_string()])]);
        let found = sql(
            &asked(vec![vec![("a", false)]]),
            Finds::Content,
            &CommentsRead::Without(hidden),
        );
        assert!(
            found.contains(r"WHEN E'o\'dd' THEN ARRAY[E'fi\'eld']::text[]"),
            "{found}"
        );
    }

    #[test]
    fn a_field_is_read_otherwise_when_what_it_says_may_change() {
        let settings = |fields: serde_json::Value| serde_json::json!({ "fields": fields });
        let field = |name: &str, label: &str, settings: serde_json::Value| {
            serde_json::json!({ "field_name": name, "field_type": "TextLong", "label": label,
                                "settings": settings })
        };
        let plain = || serde_json::json!({});
        let before = settings(serde_json::json!([
            field("kept", "Old", plain()),
            field("limited", "Limited", plain()),
            field("gone", "Gone", plain()),
        ]));
        let after = settings(serde_json::json!([
            field("kept", "New", serde_json::json!({ "filterable": true })),
            field(
                "limited",
                "Limited",
                serde_json::json!({ "access": { "view": true } })
            ),
            field("new", "New", plain()),
        ]));
        assert_eq!(read_otherwise(&before, &after), ["gone", "limited", "new"]);
        assert!(read_otherwise(&before, &before).is_empty());
    }
}
