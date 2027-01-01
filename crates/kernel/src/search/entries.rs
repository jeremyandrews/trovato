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
//! The items and the comments with any piece are read once, each row says which of them it
//! has, and the answers are put together by item ([`Asked::sql`]).
//!
//! What leaves the comments of an item out of search (its own comment setting, its
//! type's, the type's search switches) is read by the search and not by the entries, so
//! changing one of them writes no comment. Nor does a change of what a comment type says of
//! its fields: the search reads the comments that hold one as the type says now, until
//! cron has made their entries again ([`fields_changed`], [`catch_up`]).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use sqlx::PgPool;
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

/// The most words and phrases one query may hold, each counted once however often it
/// was typed: every one costs each row that holds any a comparison more, and a bit of a
/// 64 bit number. A search for more is refused, never made without some of them.
pub(crate) const MAX_PIECES: usize = 32;

/// Up to how many items the comments of each are read for an excluded word; of more,
/// every comment that has such a word is.
const FEW: usize = 2_000;

/// What the pieces of a group between two `or` ask for: the places of those wanted and
/// of those excluded in [`Asked::pieces`].
#[derive(Debug, Clone, Default)]
struct Group {
    wanted: BTreeSet<usize>,
    excluded: BTreeSet<usize>,
}

/// A query in pieces, as it was typed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Asked {
    /// `to_tsquery` text: the whole query, each of its `pieces` once and without an
    /// exclusion, all that are wanted, either of them, and all excluded, either of them.
    texts: Vec<String>,
    pieces: usize,
    groups: Vec<Group>,
    /// The site whose items and comments are read; each site's with `None`.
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

/// Which item the words of a comment count for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Of {
    /// The comment, which a listing of comments finds.
    Itself,
    /// The item it is on.
    Host,
}

impl Asked {
    /// The query `whole` of the request's site, and its `groups` of pieces, each
    /// `to_tsquery` text and whether it is excluded.
    pub(crate) fn new(whole: String, groups: Vec<Vec<(String, bool)>>) -> Self {
        let mut pieces: Vec<String> = Vec::new();
        let groups: Vec<Group> = groups
            .into_iter()
            .map(|typed| {
                let mut group = Group::default();
                for (text, excluded) in typed {
                    let at = pieces.iter().position(|p| *p == text).unwrap_or_else(|| {
                        pieces.push(text);
                        pieces.len() - 1
                    });
                    if excluded {
                        group.excluded.insert(at);
                    } else {
                        group.wanted.insert(at);
                    }
                }
                group
            })
            .collect();
        let any = |of: &dyn Fn(&Group) -> &BTreeSet<usize>| {
            let places: BTreeSet<usize> = groups.iter().flat_map(of).copied().collect();
            let texts: Vec<String> = places
                .iter()
                .map(|at| format!("({})", pieces[*at]))
                .collect();
            texts.join(" | ")
        };
        let (wanted, excluded) = (any(&|g| &g.wanted), any(&|g| &g.excluded));
        let count = pieces.len();
        let mut texts = vec![whole];
        texts.append(&mut pieces);
        texts.extend([wanted, excluded]);
        Self {
            texts,
            pieces: count,
            groups,
            site: crate::tenant_scope::tenant(),
        }
    }

    /// The query, asked of every site.
    pub(crate) fn of_every_site(mut self) -> Self {
        self.site = None;
        self
    }

    /// Whether it holds more words and phrases than a search takes ([`MAX_PIECES`]).
    pub(crate) fn is_too_long(&self) -> bool {
        self.pieces > MAX_PIECES
    }

    /// What each place of the query's texts is bound to, in their order.
    pub(crate) fn texts(&self) -> &[String] {
        &self.texts
    }

    /// The place of the text every wanted piece is in, for a rank.
    pub(crate) fn any_wanted(&self) -> usize {
        self.pieces + 1
    }

    /// That `item`, a row of the statement this is put into, is found by the query
    /// (the module's rule). `tsquery` writes the query of a place in [`Self::texts`];
    /// every other value in the text is the kernel's own, or escaped.
    ///
    /// The items and the comments that hold any wanted piece are read once, however many
    /// pieces there are: each row says by a number, a bit for each piece, which it has,
    /// and the numbers of an item and of its comments are put together. What an item and
    /// its comments have and what it has itself stay apart, because the comments of some
    /// are not searched.
    pub(crate) fn sql(
        &self,
        finds: Finds,
        comments: &CommentsRead,
        tsquery: &dyn Fn(usize) -> String,
    ) -> String {
        if self.groups.is_empty() || self.is_too_long() {
            return "FALSE".to_string();
        }
        let CommentsRead::Without(hidden) = comments else {
            return self.own_sql(tsquery);
        };
        let rows = Rows {
            asked: self,
            finds,
            hidden,
            tsquery,
        };
        let any = rows.having(self.any_wanted(), "");
        let all: String = any.join(" UNION ALL ");
        let found = format!(
            "SELECT r.h, bit_or(r.own) AS own, bit_or(r.said) AS said FROM ({all}{bare}) r \
             GROUP BY r.h HAVING {held}",
            bare = rows.without_a_wanted_word(),
            held = rows.found("bit_or(r.own) | bit_or(r.said)", false),
        );
        let found = if self.groups.iter().all(|g| g.excluded.is_empty()) {
            found
        } else {
            rows.with_the_excluded(&found)
        };
        // Whether its comments are searched is a question about the item, so each found
        // goes with both answers, and the item takes its own.
        format!(
            "(item.id, {shown}) IN (SELECT f.h, v.shown FROM ({found}) f \
               CROSS JOIN (VALUES (TRUE), (FALSE)) v(shown) \
               WHERE CASE WHEN v.shown THEN {with_comments} ELSE {alone} END)",
            shown = self.comments_are_searched("item"),
            with_comments = rows.found("f.own | f.said", true),
            alone = rows.found("f.own", true),
        )
    }

    /// [`Self::sql`] of one of several searches that all have to find an item, of a query
    /// with more words than one takes: one whose words are all too common to index asks
    /// for nothing, unless the whole query does.
    pub(crate) fn sql_of_part(
        &self,
        finds: Finds,
        comments: &CommentsRead,
        tsquery: &dyn Fn(usize) -> String,
    ) -> String {
        let words: Vec<String> = self.groups.iter().map(|g| nodes(g, tsquery)).collect();
        format!(
            "(numnode({whole}) > 0 AND ({words} = 0 OR {found}))",
            whole = tsquery(0),
            words = words.join(" + "),
            found = self.sql(finds, comments, tsquery)
        )
    }

    /// [`Self::sql`] where no comment is read: what an item holds itself.
    fn own_sql(&self, tsquery: &dyn Fn(usize) -> String) -> String {
        let groups: Vec<String> = self
            .groups
            .iter()
            .map(|group| {
                let mut asked = vec![format!("{} > 0", nodes(group, tsquery))];
                asked.extend(group.wanted.iter().map(|at| {
                    let words = tsquery(at + 1);
                    format!("(item.search_vector @@ {words} OR numnode({words}) = 0)")
                }));
                asked.extend(
                    (group.excluded.iter())
                        .map(|at| format!("NOT (item.search_vector @@ {})", tsquery(at + 1))),
                );
                asked.join(" AND ")
            })
            .collect();
        match groups.as_slice() {
            [one] => one.clone(),
            _ => format!("(({}))", groups.join(") OR (")),
        }
    }

    /// That the comments of `row` are searched: it is content, whose type alone has the
    /// switches, its own comment setting and its type's show them, and the type is in
    /// search with its comments. The types that say otherwise are few, and read once in a
    /// statement. Never `NULL`.
    fn comments_are_searched(&self, row: &str) -> String {
        let of_site = self
            .site
            .map(|site| format!(" AND s.id = '{site}'::uuid"))
            .unwrap_or_default();
        let types = |say: &str| {
            format!(
                "{row}.tenant_id::text || ' ' || {row}.type <> ALL(ARRAY( \
                     SELECT s.id::text || ' ' || t.type \
                     FROM tenant s CROSS JOIN LATERAL item_types_of(s.id) t \
                     WHERE t.kind = 'content'{of_site} AND ({say})))"
            )
        };
        format!(
            "({row}.kind = 0 AND {row}.comment_mode IS DISTINCT FROM 'hidden' AND {left_out} \
              AND (COALESCE({row}.comment_mode, '') IN ('open', 'closed') OR {hiding}))",
            left_out = types(
                "t.settings->'search'->'include' = 'false' \
                 OR t.settings->'search'->'comments' = 'false' \
                 OR t.settings->>'has_page' = 'false'"
            ),
            hiding = types("t.settings->>'comment_mode' = 'hidden'"),
        )
    }

    /// ` AND` that `row` is of the site searched.
    fn on_site(&self, row: &str) -> String {
        self.site
            .map(|site| format!(" AND {row}.tenant_id = '{site}'::uuid"))
            .unwrap_or_default()
    }
}

/// How many words that are indexed the pieces of `group` hold. The database says it while
/// it plans: a group of none finds nothing.
fn nodes(group: &Group, tsquery: &dyn Fn(usize) -> String) -> String {
    let places = group.wanted.union(&group.excluded);
    let nodes: Vec<String> = places
        .map(|at| format!("numnode({})", tsquery(at + 1)))
        .collect();
    nodes.join(" + ")
}

/// The bit of the piece at `at`.
fn bit(at: usize) -> u64 {
    1 << at
}

/// The rows a query reads, and what each of them has of it.
struct Rows<'a> {
    asked: &'a Asked,
    finds: Finds,
    /// The fields a plugin hides from the viewer, by comment type.
    hidden: &'a BTreeMap<String, Vec<String>>,
    tsquery: &'a dyn Fn(usize) -> String,
}

impl Rows<'_> {
    /// The pieces that `vector` has, as a number.
    fn bits(&self, vector: &str) -> String {
        let bits: Vec<String> = (0..self.asked.pieces)
            .map(|at| {
                let words = (self.tsquery)(at + 1);
                format!("({vector} @@ {words})::int * {}::bigint", bit(at))
            })
            .collect();
        bits.join(" + ")
    }

    /// The statements that read each row whose words match the query at `text` and for
    /// which `only` (` AND` a condition on `{row}`) holds: `h`, the item it counts for,
    /// what that one has `own`, and what was `said` in a comment on it.
    ///
    /// The items and the comments are read by an index of their own each, whose
    /// condition each statement states in literals.
    fn having(&self, text: usize, only: &str) -> Vec<String> {
        let words = (self.tsquery)(text);
        let items = match self.finds {
            Finds::Content => "e.kind = 0",
            Finds::EveryKind => "e.host_id IS NULL",
        };
        let mut rows = vec![format!(
            "SELECT e.id AS h, {bits} AS own, 0::bigint AS said FROM item e \
             WHERE {items}{site}{only} AND e.search_vector @@ {words}",
            bits = self.bits("e.search_vector"),
            site = self.asked.on_site("e"),
            only = only.replace("{row}", "e.id"),
        )];
        rows.push(self.comments(Of::Host, text, &only.replace("{row}", "c.host_id")));
        if self.finds == Finds::EveryKind {
            rows.push(self.comments(Of::Itself, text, &only.replace("{row}", "c.id")));
        }
        rows
    }

    /// The comments a visitor sees whose entries match the query at `text`.
    ///
    /// A reply whose entry waits to be made again, since a comment above it was hidden or
    /// shown, is left out until it is.
    fn comments(&self, of: Of, text: usize, only: &str) -> String {
        let bits = self.bits("w.words");
        let (id, own, said) = match of {
            Of::Itself => ("c.id", bits.as_str(), "0::bigint"),
            Of::Host => ("c.host_id", "0::bigint", bits.as_str()),
        };
        // `OFFSET 0`: read once for all the pieces.
        format!(
            "SELECT {id} AS h, {own} AS own, {said} AS said FROM item c \
             CROSS JOIN LATERAL (SELECT {words_read} AS words OFFSET 0) w \
             WHERE c.kind = 1 AND c.status = 1{site}{only} AND c.search_vector @@ {words} \
             AND NOT EXISTS (SELECT 1 FROM comment_search_pending p WHERE p.host_id = c.host_id \
                             AND c.thread > p.thread AND c.thread < p.thread || '/')",
            words_read = self.words_read(),
            site = self.asked.on_site("c"),
            words = (self.tsquery)(text),
        )
    }

    /// The words of the comment `c` this viewer may be told of: its entry's, but for a
    /// comment that holds a value in a field a plugin hides from them, whose words are
    /// made without it, and for one that holds a value in a field its type says something
    /// else of since its entry was made (`comment_search_fields`), whose are made as it
    /// says now.
    fn words_read(&self) -> String {
        let mut of_type = String::new();
        for (name, fields) in self.hidden.iter().filter(|(_, f)| !f.is_empty()) {
            let fields: Vec<String> = fields.iter().map(|f| text_literal(f)).collect();
            of_type += &format!(
                " WHEN {} THEN ARRAY[{}]::text[]",
                text_literal(name),
                fields.join(", ")
            );
        }
        let without = if of_type.is_empty() {
            String::new()
        } else {
            let hidden = format!("CASE c.type{of_type} END");
            format!(
                " WHEN jsonb_exists_any(c.fields, {hidden}) \
                 THEN comment_entry_words(c.tenant_id, c.type, c.title, c.fields, {hidden})"
            )
        };
        format!(
            "CASE{without} \
             WHEN (SELECT EXISTS (SELECT 1 FROM comment_search_fields)) \
                  AND EXISTS (SELECT 1 FROM comment_search_fields f \
                              WHERE f.tenant_id = c.tenant_id AND f.type = c.type \
                              AND jsonb_exists_any(c.fields, f.names) \
                              AND (c.host_id, c.thread) > (f.after_host, f.after_thread)) \
             THEN comment_entry_words(c.tenant_id, c.type, c.title, c.fields) \
             ELSE c.search_vector END"
        )
    }

    /// Every row that may be found, where a group asks for no word that is indexed and
    /// excludes one that is: no index finds what it is not in. The database leaves it out
    /// of the plan of any other query.
    fn without_a_wanted_word(&self) -> String {
        let bare: Vec<String> = self
            .asked
            .groups
            .iter()
            .filter(|group| !group.excluded.is_empty())
            .map(|group| {
                let only = |places: &BTreeSet<usize>| {
                    let group = Group {
                        wanted: places.clone(),
                        ..Group::default()
                    };
                    nodes(&group, self.tsquery)
                };
                let excluded = format!("{} > 0", only(&group.excluded));
                if group.wanted.is_empty() {
                    excluded
                } else {
                    format!("({} = 0 AND {excluded})", only(&group.wanted))
                }
            })
            .collect();
        if bare.is_empty() {
            return String::new();
        }
        let kinds = match self.finds {
            Finds::Content => "a.kind = 0",
            Finds::EveryKind => "a.kind <> 8",
        };
        format!(
            " UNION ALL SELECT a.id, 0::bigint, 0::bigint FROM item a WHERE {kinds}{} AND ({})",
            self.asked.on_site("a"),
            bare.join(" OR ")
        )
    }

    /// The rows of `found`, with what they have of the excluded pieces.
    ///
    /// Of a few, each is looked at; of many, everything with such a piece is read, by the
    /// index. Which of the two is known when `found` is, and the other is not begun.
    fn with_the_excluded(&self, found: &str) -> String {
        let text = self.asked.pieces + 2;
        let all = self.having(text, "").join(" UNION ALL ");
        let of_each = self.having(text, " AND {row} = m.h").join(" UNION ALL ");
        format!(
            "WITH m AS MATERIALIZED ({found}), n AS MATERIALIZED (SELECT count(*) AS n FROM m) \
             SELECT x.h, bit_or(x.own) AS own, bit_or(x.said) AS said FROM ( \
               SELECT m.h, m.own, m.said, TRUE AS found FROM m \
               UNION ALL SELECT a.h, a.own, a.said, FALSE FROM ({all}) a \
                 WHERE (SELECT n FROM n) > {FEW} \
               UNION ALL SELECT m.h, o.own, o.said, FALSE FROM m CROSS JOIN LATERAL ( \
                 SELECT bit_or(o.own) AS own, bit_or(o.said) AS said FROM ({of_each}) o) o \
                 WHERE (SELECT n FROM n) <= {FEW} \
             ) x GROUP BY x.h HAVING bool_or(x.found)"
        )
    }

    /// That what has the pieces `has` is found by a group: it has all that are wanted and,
    /// if `excluding`, none that are excluded. A piece of nothing but words too common to
    /// index is in everything that is asked for, and a group of such pieces alone finds
    /// nothing.
    fn found(&self, has: &str, excluding: bool) -> String {
        let groups: Vec<String> = self
            .asked
            .groups
            .iter()
            .map(|group| {
                let mask = |places: &BTreeSet<usize>| places.iter().map(|at| bit(*at)).sum::<u64>();
                let nothing: Vec<String> = (group.wanted.iter())
                    .map(|at| {
                        let words = (self.tsquery)(at + 1);
                        format!("(numnode({words}) = 0)::int * {}::bigint", bit(*at))
                    })
                    .collect();
                let mut asked = vec![format!("{} > 0", nodes(group, self.tsquery))];
                if !group.wanted.is_empty() {
                    let wanted = mask(&group.wanted);
                    asked.push(format!(
                        "(({has}) | ({})) & {wanted}::bigint = {wanted}::bigint",
                        nothing.join(" + ")
                    ));
                }
                if excluding && !group.excluded.is_empty() {
                    asked.push(format!("({has}) & {}::bigint = 0", mask(&group.excluded)));
                }
                asked.join(" AND ")
            })
            .collect();
        format!("(({}))", groups.join(") OR ("))
    }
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

/// Note that the comments of `site` that hold a value in a field of their type `before`,
/// now `after`, which an entry reads another way, have entries to be made again: in the
/// transaction that changes the type and without writing one of them, however many they
/// are. From then on a search reads those comments as the type says now, and cron makes
/// their entries ([`catch_up`]). Whether there is a comment of it at all.
///
/// The caller holds the type since before it changed it
/// ([`crate::models::ItemType::wait_for_comments`]), so every comment written by then is
/// seen here and by cron, and one written after it reads the type as changed.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn fields_changed(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    before: &crate::models::item_type::ItemType,
    after: &crate::models::item_type::ItemType,
) -> Result<bool> {
    if after.kind != crate::content::kind::COMMENT_KIND {
        return Ok(false);
    }
    let names = read_otherwise(&before.settings, &after.settings);
    if names.is_empty() {
        return Ok(false);
    }
    let noted = sqlx::query(
        // A change before this one may wait still: its fields begin again with these.
        "INSERT INTO comment_search_fields AS f (tenant_id, type, names) \
         SELECT $1, $2, $3 \
         WHERE EXISTS (SELECT 1 FROM item WHERE kind = 1 AND tenant_id = $1 AND type = $2) \
         ON CONFLICT (tenant_id, type) DO UPDATE \
         SET names = ARRAY(SELECT DISTINCT unnest(f.names || EXCLUDED.names)), \
             after_host = EXCLUDED.after_host, after_thread = EXCLUDED.after_thread, \
             queued = EXCLUDED.queued",
    )
    .bind(site)
    .bind(&after.type_name)
    .bind(names)
    .execute(conn)
    .await
    .context("failed to note the fields whose search entries change")?;
    Ok(noted.rows_affected() > 0)
}

/// How many comments one statement makes the entries of again, as the database does in a
/// write (`comment_entries_below`).
const BATCH: i32 = 10_000;

/// Make the entries that wait, a batch in each transaction, until none do or another
/// server is at it: those under a comment that was hidden or shown, then those of a type
/// that says something else of a field. After each batch the cached searches of the sites
/// that wait are dropped, which were answered without it. How many comments it went
/// through.
///
/// # Errors
///
/// The statement's failure. What was done stays done.
pub(crate) async fn catch_up(pool: &PgPool) -> Result<i64> {
    let replies = batches(
        pool,
        "SELECT DISTINCT i.tenant_id FROM comment_search_pending p \
         JOIN item i ON i.id = p.host_id",
        "SELECT comment_entries_catch_up($1)",
    );
    let replies = replies.await?;
    let fields = batches(
        pool,
        "SELECT DISTINCT tenant_id FROM comment_search_fields",
        "SELECT comment_entries_of_fields($1)",
    );
    Ok(replies + fields.await?)
}

/// Run `batch` while `sites` names a site that waits for it ([`catch_up`]).
async fn batches(pool: &PgPool, sites: &'static str, batch: &'static str) -> Result<i64> {
    let mut total = 0;
    loop {
        let waiting: Vec<Uuid> = sqlx::query_scalar(sites)
            .fetch_all(pool)
            .await
            .context("failed to read whose search entries wait")?;
        if waiting.is_empty() {
            return Ok(total);
        }
        let done: Option<i64> = sqlx::query_scalar(batch)
            .bind(BATCH)
            .fetch_one(pool)
            .await
            .context("failed to make the search entries of comments again")?;
        let Some(done) = done else {
            return Ok(total);
        };
        for site in waiting {
            super::reindexed(site);
        }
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
        Asked::new("whole".to_string(), groups)
    }

    fn sql(asked: &Asked, finds: Finds, comments: &CommentsRead) -> String {
        asked.sql(finds, comments, &|at| format!("q{at}"))
    }

    #[test]
    fn the_texts_are_the_whole_each_piece_once_all_wanted_and_all_excluded() {
        let asked = asked(vec![
            vec![("a", false), ("b <-> c", true), ("a", false)],
            vec![("d", false), ("a", true)],
        ]);
        assert_eq!(
            asked.texts(),
            ["whole", "a", "b <-> c", "d", "(a) | (d)", "(a) | (b <-> c)"]
        );
        assert_eq!(asked.any_wanted(), 4);
    }

    /// However many pieces there are, and however often one is typed, the items are read
    /// once and the comments once.
    #[test]
    fn the_rows_are_read_once_for_all_the_pieces() {
        let names: Vec<String> = (0..MAX_PIECES).map(|n| format!("w{n}")).collect();
        let many = |count: usize| {
            let pieces = names[..count].iter().map(|n| (n.as_str(), false));
            sql(
                &asked(vec![pieces.collect()]),
                Finds::Content,
                &CommentsRead::default(),
            )
        };
        let repeated = sql(
            &asked(vec![vec![("w0", false); 20]]),
            Finds::Content,
            &CommentsRead::default(),
        );
        assert_eq!(repeated, many(1));
        for found in [many(1), many(2), many(MAX_PIECES)] {
            assert_eq!(found.matches("FROM item ").count(), 2, "{found}");
        }
        // Nor for groups.
        let groups = names.iter().map(|n| vec![(n.as_str(), false)]).collect();
        let found = sql(&asked(groups), Finds::Content, &CommentsRead::default());
        assert_eq!(found.matches("FROM item ").count(), 2, "{found}");

        let mut pieces: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), false)).collect();
        pieces.push(("more", false));
        let too_long = asked(vec![pieces]);
        assert!(too_long.is_too_long());
        assert_eq!(
            sql(&too_long, Finds::Content, &CommentsRead::default()),
            "FALSE"
        );
    }

    /// The kind is a literal in every part, so that each part is read by its index.
    #[test]
    fn a_piece_is_looked_for_in_the_items_and_in_the_comments() {
        let one = asked(vec![vec![("a", false), ("b", true)]]);
        let found = sql(&one, Finds::Content, &CommentsRead::default());
        for part in [
            "FROM item e WHERE e.kind = 0 AND e.search_vector @@ q3",
            "WHERE c.kind = 1 AND c.status = 1 AND c.search_vector @@ q3",
            // Nothing wanted that is indexed: no index finds what does not have `b`.
            "FROM item a WHERE a.kind = 0 AND ((numnode(q1) = 0 AND numnode(q2) > 0))",
            // The excluded, of each item found or of all.
            "FROM item e WHERE e.kind = 0 AND e.search_vector @@ q4",
            "FROM item e WHERE e.kind = 0 AND e.id = m.h AND e.search_vector @@ q4",
            "c.status = 1 AND c.host_id = m.h AND c.search_vector @@ q4",
            "& 2::bigint = 0",
        ] {
            assert!(found.contains(part), "{part}\nin {found}");
        }
        let every = sql(&one, Finds::EveryKind, &CommentsRead::default());
        assert!(every.contains("e.host_id IS NULL"), "{every}");
        assert!(every.contains("SELECT c.id AS h"), "{every}");
    }

    #[test]
    fn without_comments_only_the_items_own_words_are_asked() {
        let both = asked(vec![vec![("a", false), ("b", true)]]);
        assert_eq!(
            sql(&both, Finds::Content, &CommentsRead::Nothing),
            "numnode(q1) + numnode(q2) > 0 \
             AND (item.search_vector @@ q1 OR numnode(q1) = 0) \
             AND NOT (item.search_vector @@ q2)"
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
