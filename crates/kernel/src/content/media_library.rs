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
//! The rows are the ids alone. What a page shows of each is read by primary
//! key, by the page (`crate::routes::media_library`).
//!
//! The list has no viewer: whoever may open the library (`access media
//! overview`) sees every media item of the site, as the media rule says
//! ([`crate::access::media`]).

use anyhow::{Context, Result};
use sqlx::AssertSqlSafe;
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
}

/// The page `turn` names of the current site's media under `sort`, of the type
/// `item_type` alone when one is named.
///
/// A page before a row that is not full, and one after a row that is empty,
/// become the first page: rows were deleted since the link was drawn, and a
/// short or empty page would hide that the list goes on.
///
/// # Errors
///
/// The statement's failure.
pub async fn page(
    pool: &sqlx::PgPool,
    sort: LibrarySort,
    item_type: Option<&str>,
    turn: Turn,
) -> Result<LibraryPage> {
    let (mut rows, more) = read(pool, sort, item_type, &turn).await?;
    let start_over = match turn {
        Turn::First => false,
        Turn::After(_) => rows.is_empty(),
        Turn::Before(_) => rows.len() < PER_PAGE,
    };
    let (before, after) = if start_over {
        let first = read(pool, sort, item_type, &Turn::First).await?;
        rows = first.0;
        (false, first.1)
    } else {
        match turn {
            Turn::First => (false, more),
            Turn::After(_) => (true, more),
            Turn::Before(_) => (more, true),
        }
    };
    Ok(LibraryPage {
        previous: rows.first().filter(|_| before).cloned(),
        next: rows.last().filter(|_| after).cloned(),
        ids: rows.into_iter().map(|row| row.id).collect(),
    })
}

/// The rows of `turn` in the sort's order, and whether there are more past
/// them in the direction it was read.
async fn read(
    pool: &sqlx::PgPool,
    sort: LibrarySort,
    item_type: Option<&str>,
    turn: &Turn,
) -> Result<(Vec<Cursor>, bool)> {
    let backwards = matches!(turn, Turn::Before(_));
    let sql = page_sql(sort, item_type.is_some(), turn);
    // The site is the request's, or the default one outside a request.
    let tenant = crate::tenant_scope::write_tenant();
    let cursor = match turn {
        Turn::First => None,
        Turn::After(cursor) | Turn::Before(cursor) => Some(cursor),
    };
    let mut rows: Vec<Cursor> = if sort.by_name() {
        let mut query = sqlx::query_as::<_, (Uuid, String)>(AssertSqlSafe(sql)).bind(tenant);
        if let Some(item_type) = item_type {
            query = query.bind(item_type);
        }
        if let Some(Cursor { id, key }) = cursor {
            let SortKey::Name(name) = key else {
                anyhow::bail!("a place among times is no place among names");
            };
            query = query.bind(name).bind(id);
        }
        query
            .fetch_all(pool)
            .await
            .context("read a page of the media library")?
            .into_iter()
            .map(|(id, name)| Cursor {
                id,
                key: SortKey::Name(name),
            })
            .collect()
    } else {
        let mut query = sqlx::query_as::<_, (Uuid, i64)>(AssertSqlSafe(sql)).bind(tenant);
        if let Some(item_type) = item_type {
            query = query.bind(item_type);
        }
        if let Some(Cursor { id, key }) = cursor {
            let SortKey::Time(at) = key else {
                anyhow::bail!("a place among names is no place among times");
            };
            query = query.bind(at).bind(id);
        }
        query
            .fetch_all(pool)
            .await
            .context("read a page of the media library")?
            .into_iter()
            .map(|(id, at)| Cursor {
                id,
                key: SortKey::Time(at),
            })
            .collect()
    };
    let more = rows.len() > PER_PAGE;
    rows.truncate(PER_PAGE);
    if backwards {
        rows.reverse();
    }
    Ok((rows, more))
}

/// The statement of a page: `$1` is the site, then the type when `typed`, then
/// the cursor's key and id. Built from the fixed text of `sort` alone. The
/// limit is written in it, so the plan Postgres keeps is made for 51 rows.
fn page_sql(sort: LibrarySort, typed: bool, turn: &Turn) -> String {
    let key = sort.key();
    let descending = sort.descending() != matches!(turn, Turn::Before(_));
    let direction = if descending { "DESC" } else { "ASC" };
    let (of_type, next) = if typed {
        (" AND item.type = $2", 3)
    } else {
        ("", 2)
    };
    let past = match turn {
        Turn::First => String::new(),
        Turn::After(_) | Turn::Before(_) => format!(
            " AND ({key}, item.id) {} (${next}, ${})",
            if descending { "<" } else { ">" },
            next + 1
        ),
    };
    format!(
        "SELECT item.id, {key} FROM item WHERE item.tenant_id = $1 AND {}{of_type}{past} \
         ORDER BY {key} {direction}, item.id {direction} LIMIT {}",
        media_predicate_qualified(),
        PER_PAGE + 1
    )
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

    #[test]
    fn a_page_before_reads_the_sort_backwards() {
        let cursor = Cursor {
            id: Uuid::nil(),
            key: SortKey::Time(1),
        };
        assert_eq!(
            page_sql(LibrarySort::Newest, true, &Turn::After(cursor.clone())),
            "SELECT item.id, item.created FROM item WHERE item.tenant_id = $1 \
             AND item.kind = 5 AND item.type = $2 AND (item.created, item.id) < ($3, $4) \
             ORDER BY item.created DESC, item.id DESC LIMIT 51"
        );
        assert_eq!(
            page_sql(LibrarySort::Newest, false, &Turn::Before(cursor)),
            "SELECT item.id, item.created FROM item WHERE item.tenant_id = $1 \
             AND item.kind = 5 AND (item.created, item.id) > ($2, $3) \
             ORDER BY item.created ASC, item.id ASC LIMIT 51"
        );
    }
}
