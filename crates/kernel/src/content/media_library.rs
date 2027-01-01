//! The media library's list (BG15 part 7): every media item of the current
//! site, published or not, one page at a time.
//!
//! A page is read by a cursor, never by a number: it is the 50 rows after (or
//! before) a row, found by comparing the pair of sort key and id with that
//! row's. Each sort, alone or with one type, has a partial index over the media
//! items in exactly that order, so a page is one scan of 51 index entries
//! however many media the site holds. Oldest first and Z to A read the index of
//! newest first and A to Z backwards.
//!
//! The filters (BG15 part 8, [`Filters`]): a type is in every sort's index,
//! and one author, "mine" included, has an index of its own by age. Status,
//! language, another author under another sort, missing alternative text and
//! words are tested row by row while the sort's index is walked, at most
//! [`EXAMINED`] rows a page: a page that finds fewer than [`PER_PAGE`] among
//! them shows those, and the list goes on from the last row examined
//! ("continue searching"). No filter ranks, and none counts its matches.
//!
//! The rows are the ids alone. What a page shows of each is read by primary
//! key, by the page (`crate::routes::media_library`).
//!
//! The list has no viewer: whoever may open the library (`access media
//! overview`) sees every media item of the site, as the media rule says
//! ([`crate::access::media`]).

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, Row};
use uuid::Uuid;

use crate::content::kind::media_predicate_qualified;

/// Media on a page.
pub const PER_PAGE: usize = 50;

/// The library's sorts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LibrarySort {
    /// Newest first.
    #[default]
    Newest,
    /// Oldest first.
    Oldest,
    /// By name, A to Z, whatever the case.
    Name,
    /// By name, Z to A.
    NameDesc,
    /// Most recently changed first.
    Changed,
}

impl LibrarySort {
    /// Every sort, in the order the page offers them.
    pub const ALL: [LibrarySort; 5] = [
        LibrarySort::Newest,
        LibrarySort::Oldest,
        LibrarySort::Name,
        LibrarySort::NameDesc,
        LibrarySort::Changed,
    ];

    /// The sort's word in an address.
    pub const fn word(self) -> &'static str {
        match self {
            LibrarySort::Newest => "newest",
            LibrarySort::Oldest => "oldest",
            LibrarySort::Name => "name",
            LibrarySort::NameDesc => "name-desc",
            LibrarySort::Changed => "changed",
        }
    }

    /// The sort an address names, if it is one.
    pub fn of_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|sort| sort.word() == word)
    }

    /// What it sorts by, as SQL: the expression its index holds.
    const fn key(self) -> &'static str {
        match self {
            LibrarySort::Newest | LibrarySort::Oldest => "item.created",
            LibrarySort::Name | LibrarySort::NameDesc => "lower(item.title)",
            LibrarySort::Changed => "item.changed",
        }
    }

    /// Whether the largest key comes first.
    const fn descending(self) -> bool {
        matches!(
            self,
            LibrarySort::Newest | LibrarySort::NameDesc | LibrarySort::Changed
        )
    }

    /// Whether it sorts by a name rather than a time.
    const fn by_name(self) -> bool {
        matches!(self, LibrarySort::Name | LibrarySort::NameDesc)
    }
}

/// The value a row is sorted by.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SortKey {
    Time(i64),
    Name(String),
}

/// A row's place in a sort: its key and its id, which tells rows of one key
/// apart. In an address it is the id, a dot, and the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    id: Uuid,
    key: SortKey,
}

impl Cursor {
    /// The place `token` names in `sort`. `None` for anything else, a place in
    /// a sort by another kind of key included.
    pub fn parse(sort: LibrarySort, token: &str) -> Option<Self> {
        let (id, key) = token.split_once('.')?;
        let id = Uuid::parse_str(id).ok()?;
        let key = if sort.by_name() {
            // Postgres refuses a NUL in text, and no title holds one.
            SortKey::Name(Some(key).filter(|k| !k.contains('\0'))?.to_string())
        } else {
            SortKey::Time(key.parse().ok()?)
        };
        Some(Self { id, key })
    }

    /// The cursor as an address carries it, before percent encoding.
    pub fn token(&self) -> String {
        match &self.key {
            SortKey::Time(at) => format!("{}.{at}", self.id),
            SortKey::Name(name) => format!("{}.{name}", self.id),
        }
    }
}

/// The most rows a page of a filter the sort's index does not hold examines
/// (BG15 part 8). A page that finds fewer than [`PER_PAGE`] among them shows
/// those, with "continue searching" from the last row examined.
pub const EXAMINED: usize = 5000;

/// What the library is narrowed to, beyond its sort. Each value is bound;
/// none is ever written into a statement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// One type of media: every sort has an index with the type.
    pub item_type: Option<String>,
    /// Published (1) or unpublished (0).
    pub status: Option<i16>,
    /// One language.
    pub language: Option<String>,
    /// One author, "mine" included: newest or oldest first, without a type,
    /// it has an index of its own.
    pub author: Option<Uuid>,
    /// Images whose alternative text is empty and that are not marked
    /// decorative: the types named here, which are the image types.
    pub missing_alt: Option<Vec<String>>,
    /// Words, every one of which a media item's search vector must hold.
    pub words: Option<String>,
}

impl Filters {
    /// Whether the author is held by an index under `sort`: newest or oldest
    /// first, with no type.
    fn author_indexed(&self, sort: LibrarySort) -> bool {
        self.author.is_some()
            && self.item_type.is_none()
            && matches!(sort, LibrarySort::Newest | LibrarySort::Oldest)
    }

    /// Whether a page under `sort` tests rows one by one, with the bound.
    pub fn bounded(&self, sort: LibrarySort) -> bool {
        self.status.is_some()
            || self.language.is_some()
            || (self.author.is_some() && !self.author_indexed(sort))
            || self.missing_alt.is_some()
            || self.words.is_some()
    }
}

/// Which page to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Turn {
    /// The first.
    #[default]
    First,
    /// The one that starts after this row.
    After(Cursor),
    /// The one that ends before this row.
    Before(Cursor),
}

/// One page of the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryPage {
    /// The media items, in the sort's order.
    pub ids: Vec<Uuid>,
    /// The row the page before ends before, when there is one.
    pub previous: Option<Cursor>,
    /// The row the next page starts after, when there is one.
    pub next: Option<Cursor>,
    /// Whether `next` is the last row examined rather than the last row
    /// shown: the page met the bound with fewer than a page of matches, and
    /// the search goes on from there.
    pub searching: bool,
}

/// The page `turn` names of the current site's media under `sort`, narrowed
/// by `filters`.
///
/// A page that the sort's index holds whole is one scan of [`PER_PAGE`] + 1
/// index entries. One with a filter the index does not hold walks the same
/// index and tests each row, [`EXAMINED`] rows at most.
///
/// A page before a row that is not full, and an unfiltered one after a row
/// that is empty, become the first page: rows were deleted since the link was
/// drawn, and a short or empty page would hide that the list goes on. A
/// filtered one that walked back to the start shows what it found there
/// instead, so no request examines more than [`EXAMINED`] rows, and a filtered
/// page with no match still links to the pages on either side of it.
///
/// # Errors
///
/// The statement's failure.
pub async fn page(
    pool: &sqlx::PgPool,
    sort: LibrarySort,
    filters: &Filters,
    turn: Turn,
) -> Result<LibraryPage> {
    let read = Read {
        sort,
        filters,
        bounded: filters.bounded(sort),
    };
    let mut got = read.run(pool, &turn).await?;
    let start_over = match turn {
        Turn::First => false,
        // A filtered walk that found nothing after a row has found the end.
        Turn::After(_) => got.rows.is_empty() && !read.bounded,
        // A filtered walk back to the start shows what it found there: a
        // second walk from the start could examine another EXAMINED rows in
        // the same request. Only one that examined nothing starts over.
        Turn::Before(_) => {
            got.rows.len() < PER_PAGE
                && got.examined_to.is_none()
                && (!read.bounded || got.first_examined.is_none())
        }
    };
    let turn = if start_over { Turn::First } else { turn };
    if start_over {
        got = read.run(pool, &Turn::First).await?;
    }
    let rows = got.rows;
    let mut page = LibraryPage::default();
    match &turn {
        Turn::First | Turn::After(_) => {
            page.previous = match &turn {
                Turn::After(from) => rows
                    .first()
                    .cloned()
                    // A filtered page with no match keeps its way back: the
                    // page before ends before the first row examined, which
                    // follows the row this page starts after.
                    .or_else(|| got.first_examined.clone())
                    .or_else(|| Some(from.clone())),
                _ => None,
            };
            if got.more {
                page.next = rows.last().cloned();
            } else if let Some(examined) = got.examined_to {
                page.next = Some(examined);
                page.searching = true;
            }
        }
        Turn::Before(_) => {
            // A page with no match keeps its way forward: the page after
            // starts after the first row examined, which is the row just
            // before the one this page ends before.
            page.next = rows.last().cloned().or_else(|| got.first_examined.clone());
            page.previous = if got.more {
                rows.first().cloned()
            } else {
                // Met the bound going back: the search goes on before the
                // last row examined.
                got.examined_to
            };
        }
    }
    page.ids = rows.into_iter().map(|row| row.id).collect();
    Ok(page)
}

/// What one statement of a page found.
struct Found {
    /// The rows to show, in the sort's order.
    rows: Vec<Cursor>,
    /// Whether there are more matches past them, in the direction read.
    more: bool,
    /// The last row examined, when a bounded walk met its bound with fewer
    /// than a page of matches.
    examined_to: Option<Cursor>,
    /// The first row a bounded walk examined, a match or not: where a page
    /// with no match links back to. `None` when it examined nothing.
    first_examined: Option<Cursor>,
}

/// How a page is read.
struct Read<'a> {
    sort: LibrarySort,
    filters: &'a Filters,
    bounded: bool,
}

impl Read<'_> {
    /// The rows of `turn`.
    async fn run(&self, pool: &sqlx::PgPool, turn: &Turn) -> Result<Found> {
        let backwards = matches!(turn, Turn::Before(_));
        let (sql, binds) = self.sql(turn);
        // The site is the request's, or the default one outside a request.
        let tenant = crate::tenant_scope::write_tenant();
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(tenant);
        for bind in binds {
            query = match bind {
                Bind::Text(text) => query.bind(text),
                Bind::Texts(texts) => query.bind(texts),
                Bind::Id(id) => query.bind(id),
                Bind::Small(n) => query.bind(n),
                Bind::Big(n) => query.bind(n),
            };
        }
        let sort = self.sort;
        let fetched = query
            .fetch_all(pool)
            .await
            .context("read a page of the media library")?;
        let mut rows = Vec::with_capacity(fetched.len());
        let mut examined_to = None;
        let mut first_examined = None;
        let mut ordered = Vec::with_capacity(fetched.len());
        for row in fetched {
            let key = if sort.by_name() {
                SortKey::Name(row.try_get(1)?)
            } else {
                SortKey::Time(row.try_get(1)?)
            };
            let cursor = Cursor {
                id: row.try_get(0)?,
                key,
            };
            let (hit, n): (bool, i64) = if self.bounded {
                (row.try_get(2)?, row.try_get(3)?)
            } else {
                (true, 0)
            };
            ordered.push((n, hit, cursor));
        }
        // The walk's own order, which the statement keeps but never promises.
        ordered.sort_by_key(|(n, ..)| *n);
        let bound = i64::try_from(EXAMINED).unwrap_or(i64::MAX);
        for (n, hit, cursor) in ordered {
            if self.bounded && n == bound {
                examined_to = Some(cursor.clone());
            }
            if self.bounded && n == 1 {
                first_examined = Some(cursor.clone());
            }
            if hit {
                rows.push(cursor);
            }
        }
        let more = rows.len() > PER_PAGE;
        rows.truncate(PER_PAGE);
        if more {
            examined_to = None;
        }
        if backwards {
            rows.reverse();
        }
        Ok(Found {
            rows,
            more,
            examined_to,
            first_examined,
        })
    }

    /// The statement of a page and what it binds after the site at `$1`. Its
    /// text is built from the fixed text of the sort and of which filters are
    /// asked for alone; every value is a parameter. The limits are written in
    /// it, so the plan Postgres keeps is made for them.
    fn sql(&self, turn: &Turn) -> (String, Vec<Bind>) {
        let sort = self.sort;
        let filters = self.filters;
        let key = sort.key();
        let descending = sort.descending() != matches!(turn, Turn::Before(_));
        let direction = if descending { "DESC" } else { "ASC" };
        let mut binds = Vec::new();
        let mut next = 2;
        let mut param = |bind: Bind, binds: &mut Vec<Bind>| {
            binds.push(bind);
            let at = format!("${next}");
            next += 1;
            at
        };
        let mut scope = String::new();
        if let Some(item_type) = &filters.item_type {
            let at = param(Bind::Text(item_type.clone()), &mut binds);
            scope.push_str(&format!(" AND item.type = {at}"));
        }
        let author_indexed = filters.author_indexed(sort);
        if let (true, Some(author)) = (author_indexed, filters.author) {
            let at = param(Bind::Id(author), &mut binds);
            scope.push_str(&format!(" AND item.author_id = {at}"));
        }
        if let Turn::After(cursor) | Turn::Before(cursor) = turn {
            let at_key = param(
                match &cursor.key {
                    SortKey::Name(name) => Bind::Text(name.clone()),
                    SortKey::Time(at) => Bind::Big(*at),
                },
                &mut binds,
            );
            let at_id = param(Bind::Id(cursor.id), &mut binds);
            scope.push_str(&format!(
                " AND ({key}, item.id) {} ({at_key}, {at_id})",
                if descending { "<" } else { ">" },
            ));
        }
        let media = media_predicate_qualified();
        if !self.bounded {
            return (
                format!(
                    "SELECT item.id, {key} FROM item WHERE item.tenant_id = $1 AND {media}{scope} \
                     ORDER BY {key} {direction}, item.id {direction} LIMIT {}",
                    PER_PAGE + 1
                ),
                binds,
            );
        }
        let mut tests = Vec::new();
        if let Some(status) = filters.status {
            let at = param(Bind::Small(status), &mut binds);
            tests.push(format!("item.status = {at}"));
        }
        if let Some(language) = &filters.language {
            let at = param(Bind::Text(language.clone()), &mut binds);
            tests.push(format!("item.language = {at}"));
        }
        if let (false, Some(author)) = (author_indexed, filters.author) {
            let at = param(Bind::Id(author), &mut binds);
            tests.push(format!("item.author_id = {at}"));
        }
        if let Some(types) = &filters.missing_alt {
            let at = param(Bind::Texts(types.clone()), &mut binds);
            tests.push(format!(
                "(item.type = ANY({at}::text[]) AND {} IS NULL)",
                crate::content::media::alt_sql("item")
            ));
        }
        if let Some(words) = &filters.words {
            let at = param(Bind::Text(words.clone()), &mut binds);
            tests.push(format!(
                "item.search_vector @@ plainto_tsquery('english', {at})"
            ));
        }
        let hit = tests.join(" AND ");
        // The walk: the sort's index, EXAMINED rows at most, each tested and
        // numbered in its order. The page is the first matches, the first
        // row examined, and the last when the walk got that far. A page and
        // one match more, and the first row examined when it is no match,
        // are PER_PAGE + 2 rows; fewer matches leave room for the last.
        (
            format!(
                "SELECT walk.id, walk.key, walk.hit, walk.n FROM (\
                 SELECT item.id, {key} AS key, COALESCE({hit}, false) AS hit, \
                 row_number() OVER (ORDER BY {key} {direction}, item.id {direction}) AS n \
                 FROM item WHERE item.tenant_id = $1 AND {media}{scope} \
                 ORDER BY {key} {direction}, item.id {direction} LIMIT {EXAMINED}) walk \
                 WHERE walk.hit OR walk.n = 1 OR walk.n = {EXAMINED} LIMIT {}",
                PER_PAGE + 2
            ),
            binds,
        )
    }
}

/// A value a page's statement binds.
enum Bind {
    Text(String),
    Texts(Vec<String>),
    Id(Uuid),
    Small(i16),
    Big(i64),
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_sort_is_found_by_its_word_alone() {
        for sort in LibrarySort::ALL {
            assert_eq!(LibrarySort::of_word(sort.word()), Some(sort));
        }
        assert_eq!(LibrarySort::of_word("created DESC"), None);
        assert_eq!(LibrarySort::of_word(""), None);
    }

    #[test]
    fn a_cursor_reads_back_what_it_wrote() {
        let id = Uuid::now_v7();
        for (sort, key) in [
            (LibrarySort::Newest, SortKey::Time(1_700_000_000)),
            (LibrarySort::Changed, SortKey::Time(-5)),
            (LibrarySort::Name, SortKey::Name("mr. fox & co".to_string())),
            (LibrarySort::NameDesc, SortKey::Name(String::new())),
        ] {
            let cursor = Cursor { id, key };
            assert_eq!(Cursor::parse(sort, &cursor.token()), Some(cursor));
        }
    }

    #[test]
    fn anything_else_is_no_cursor() {
        let id = Uuid::now_v7();
        for token in ["", ".", "5", &format!("{id}"), &format!("{id}.soon")] {
            assert_eq!(Cursor::parse(LibrarySort::Newest, token), None, "{token}");
        }
        let nul = format!("{id}.a\0b");
        assert_eq!(Cursor::parse(LibrarySort::Name, &nul), None);
        assert_eq!(Cursor::parse(LibrarySort::Name, "x.a"), None);
    }

    /// The text of a page's statement under `sort` and `filters`.
    fn page_sql(sort: LibrarySort, filters: &Filters, turn: &Turn) -> String {
        let read = Read {
            sort,
            filters,
            bounded: filters.bounded(sort),
        };
        read.sql(turn).0
    }

    fn typed() -> Filters {
        Filters {
            item_type: Some("image".to_string()),
            ..Filters::default()
        }
    }

    #[test]
    fn a_page_before_reads_the_sort_backwards() {
        let cursor = Cursor {
            id: Uuid::nil(),
            key: SortKey::Time(1),
        };
        assert_eq!(
            page_sql(LibrarySort::Newest, &typed(), &Turn::After(cursor.clone())),
            "SELECT item.id, item.created FROM item WHERE item.tenant_id = $1 \
             AND item.kind = 5 AND item.type = $2 AND (item.created, item.id) < ($3, $4) \
             ORDER BY item.created DESC, item.id DESC LIMIT 51"
        );
        assert_eq!(
            page_sql(
                LibrarySort::Newest,
                &Filters::default(),
                &Turn::Before(cursor)
            ),
            "SELECT item.id, item.created FROM item WHERE item.tenant_id = $1 \
             AND item.kind = 5 AND (item.created, item.id) > ($2, $3) \
             ORDER BY item.created ASC, item.id ASC LIMIT 51"
        );
    }

    #[test]
    fn mine_by_age_is_held_by_its_index_and_by_name_is_tested() {
        let mine = Filters {
            author: Some(Uuid::nil()),
            ..Filters::default()
        };
        assert!(!mine.bounded(LibrarySort::Newest));
        assert!(!mine.bounded(LibrarySort::Oldest));
        assert!(mine.bounded(LibrarySort::Name));
        assert!(mine.bounded(LibrarySort::Changed));
        let typed_mine = Filters {
            item_type: Some("image".to_string()),
            ..mine.clone()
        };
        assert!(
            typed_mine.bounded(LibrarySort::Newest),
            "one index at a time"
        );
        assert_eq!(
            page_sql(LibrarySort::Newest, &mine, &Turn::First),
            "SELECT item.id, item.created FROM item WHERE item.tenant_id = $1 \
             AND item.kind = 5 AND item.author_id = $2 \
             ORDER BY item.created DESC, item.id DESC LIMIT 51"
        );
    }

    #[test]
    fn a_bounded_page_walks_the_sorts_index_at_most_5000_rows() {
        let filters = Filters {
            status: Some(0),
            words: Some("boat".to_string()),
            ..typed()
        };
        let cursor = Cursor {
            id: Uuid::nil(),
            key: SortKey::Name("m".to_string()),
        };
        assert_eq!(
            page_sql(LibrarySort::Name, &filters, &Turn::After(cursor)),
            "SELECT walk.id, walk.key, walk.hit, walk.n FROM (SELECT item.id, lower(item.title) AS key, \
             COALESCE(item.status = $5 AND item.search_vector @@ plainto_tsquery('english', $6), false) AS hit, \
             row_number() OVER (ORDER BY lower(item.title) ASC, item.id ASC) AS n \
             FROM item WHERE item.tenant_id = $1 AND item.kind = 5 AND item.type = $2 \
             AND (lower(item.title), item.id) > ($3, $4) \
             ORDER BY lower(item.title) ASC, item.id ASC LIMIT 5000) walk \
             WHERE walk.hit OR walk.n = 1 OR walk.n = 5000 LIMIT 52"
        );
    }
}
