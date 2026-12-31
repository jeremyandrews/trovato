//! The media a form's `Media` fields list (BG15 parts 10 and 11), and which of
//! an item's media its visitors are not shown.
//!
//! A form reads only the media chosen, or listed when it was last shown, in one
//! statement for all its `Media` fields ([`ItemService::media_listed`]). The
//! others are found by a search ([`ItemService::find_media`]): the newest
//! [`NEWEST`] media of the field's types that the editor may use
//! ([`crate::access::media::may_use_sql`]) and that hold the words.
//!
//! A search is one scan for each type, of the index that holds the type's media
//! by time, and examines at most [`EXAMINED`] rows in all, however many media
//! the site holds and however few of them match. One that stops there, or that
//! fills its page, says where it stopped ([`Place`]), and the next goes on from
//! that row.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::item_service::ItemService;
use crate::access::ViewerFacts;
use crate::content::kind::{MEDIA_CODE, media_predicate_qualified};
use crate::tap::UserContext;

/// How many media items one search offers.
pub const NEWEST: usize = 50;

/// How many rows one search examines, all its types together.
pub const EXAMINED: usize = 5_000;

/// One media item a field's select lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaChoice {
    /// The media item.
    pub id: Uuid,
    /// Its name; `None` for a chosen one the editor may not view, or that is
    /// gone: it is listed, so that a save keeps it, and named to nobody.
    pub name: Option<String>,
    /// Whether every reader of an item that uses it is shown it: published, on
    /// Live and in no group.
    pub shown: bool,
}

/// A media item's place among the others, newest first: its time and its id,
/// which tells those of one second apart. As text it is the id, a dot and the
/// time, as in the library ([`crate::content::media_library::Cursor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    created: i64,
    id: Uuid,
}

impl Place {
    /// Before every media item: where a first search starts.
    const START: Self = Self {
        created: i64::MAX,
        id: Uuid::max(),
    };

    /// The place `token` names, if it is one.
    pub fn parse(token: &str) -> Option<Self> {
        let (id, created) = token.split_once('.')?;
        Some(Self {
            created: created.parse().ok()?,
            id: Uuid::parse_str(id).ok()?,
        })
    }

    /// The place as a form's state keeps it. It is never sent to a browser: the
    /// row it names may be one the editor may not see.
    pub fn token(&self) -> String {
        format!("{}.{}", self.id, self.created)
    }
}

/// What one search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The media items, newest first.
    pub media: Vec<MediaChoice>,
    /// Where a search for older ones goes on; `None` when there are none.
    pub older: Option<Place>,
}

/// A media item with whether readers are shown it.
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    title: String,
    shown: bool,
}

/// One row a search answers: a media item that matches, or the last one its
/// type's scan examined.
#[derive(sqlx::FromRow)]
struct FoundRow {
    /// The type's position among those searched, from 1.
    scan: i64,
    id: Uuid,
    title: String,
    created: i64,
    hit: bool,
    /// How many rows of the scan came before it, itself counted.
    examined: i64,
    shown: bool,
}

/// The rows of each type's scan, each scan newest first, as one list, newest
/// first: `bound` is how many rows a scan examined at most.
///
/// A scan that stopped, at its bound or with a page full, says nothing about
/// what is older than its last row. The list therefore ends at the newest of
/// those last rows, and the next search goes on from there.
fn merged(rows: Vec<FoundRow>, bound: i64) -> Found {
    let mut last: HashMap<i64, (usize, bool, Place)> = HashMap::new();
    for row in &rows {
        let scan = last.entry(row.scan).or_insert((0, false, Place::START));
        scan.0 += usize::from(row.hit);
        scan.1 |= row.examined >= bound;
        scan.2 = Place {
            created: row.created,
            id: row.id,
        };
    }
    let mut older = last
        .values()
        .filter(|(hits, bounded, _)| *bounded || *hits >= NEWEST)
        .map(|(_, _, place)| *place)
        .max();
    let mut media: Vec<(Place, MediaChoice)> = rows
        .into_iter()
        .filter(|row| row.hit)
        .map(|row| {
            let place = Place {
                created: row.created,
                id: row.id,
            };
            let choice = MediaChoice {
                id: row.id,
                name: Some(row.title),
                shown: row.shown,
            };
            (place, choice)
        })
        .filter(|(place, _)| older.is_none_or(|end| *place >= end))
        .collect();
    media.sort_by_key(|(place, _)| std::cmp::Reverse(*place));
    // A full list goes on from its last row, also when every scan ended.
    if media.len() > NEWEST || (media.len() == NEWEST && older.is_none()) {
        media.truncate(NEWEST);
        older = media.last().map(|(place, _)| *place);
    }
    Found {
        media: media.into_iter().map(|(_, choice)| choice).collect(),
        older,
    }
}

impl ItemService {
    /// The media items `ids`, in one statement and in no order: each with its
    /// name when `editor` may use it, or when the item they edit holds it
    /// (`held`) and shows it to its readers. One that is missing from the answer
    /// is gone, or not theirs to know about.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn media_listed(
        &self,
        editor: &UserContext,
        ids: &[Uuid],
        held: &[Uuid],
    ) -> Result<HashMap<Uuid, MediaChoice>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        // Constant SQL but for the media rule's own text; every value is bound.
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT m.id, m.title, m.shown FROM (\
               SELECT item.id, item.title, {may_use} AS usable, {shown} AS shown FROM item \
               WHERE item.id = ANY($1) AND {media} AND item.tenant_id = $3 \
                 AND ($2::uuid IS NOT NULL)) m \
             WHERE m.usable OR (m.shown AND m.id = ANY($4))",
            may_use = crate::access::media::may_use_sql(&ViewerFacts::of(editor), "$2"),
            shown = crate::access::files::shown_to_readers("item"),
            media = media_predicate_qualified(),
        )))
        .bind(ids)
        .bind(editor.id)
        .bind(crate::tenant_scope::write_tenant())
        .bind(held)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to read the media a form lists")?;
        Ok(rows.into_iter().map(|row| (row.id, row.into())).collect())
    }

    /// The newest `NEWEST` media items of `types` (every type when none) that
    /// `editor` may use and that hold `words` (any, when empty), past `after`.
    /// One statement, which examines at most `EXAMINED` rows.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn find_media(
        &self,
        editor: &UserContext,
        types: &[String],
        words: &str,
        after: Option<Place>,
    ) -> Result<Found> {
        let mut seen = HashSet::new();
        let types: Vec<&str> = types
            .iter()
            .map(String::as_str)
            .filter(|t| seen.insert(*t))
            .collect();
        // Every type is one scan, of the index over all of them.
        let (scans, of_type) = if types.is_empty() {
            (vec![""], "")
        } else {
            (types, " AND item.type = scan.type")
        };
        let bound = i64::try_from((EXAMINED / scans.len()).max(1)).unwrap_or(1);
        let after = after.unwrap_or(Place::START);
        // Postgres refuses a NUL in text, and no media item holds one.
        let words = words.replace('\0', " ");
        // Constant SQL but for the media rule's own text; every value is bound.
        // The limit of the innermost query is what bounds a search: whether a
        // row may be used and holds the words is asked of the rows it reads, and
        // the last of them is answered too, matching or not.
        // The site comes first in the order, as in the index, and as a list of
        // one, which the planner does not fold away: no index on the time alone
        // can then give the order, and read through the rest of the site for it.
        let rows: Vec<FoundRow> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT scan.place AS scan, found.id, found.title, found.created, found.hit, \
                    found.examined, found.shown \
             FROM unnest($3::text[]) WITH ORDINALITY AS scan(type, place) \
             CROSS JOIN LATERAL (\
               SELECT item.id, item.title, item.created, item.hit, item.examined, \
                      {shown} AS shown \
               FROM (\
                 SELECT item.id, item.title, item.created, item.status, item.stage_id, \
                        item.tenant_id, ({may_use} AND ($4 = '' OR COALESCE(item.search_vector @@ \
                          websearch_to_tsquery('english', $4), FALSE))) AS hit, \
                        row_number() OVER (ORDER BY item.tenant_id, item.created DESC, item.id DESC) \
                          AS examined \
                 FROM (\
                   SELECT item.id, item.title, item.created, item.status, item.stage_id, \
                          item.kind, item.author_id, item.search_vector, item.tenant_id \
                   FROM item \
                   WHERE item.tenant_id = ANY($1) AND {media} AND ($2::uuid IS NOT NULL){of_type} \
                     AND (item.created, item.id) < ($5, $6) \
                   ORDER BY item.tenant_id, item.created DESC, item.id DESC LIMIT $7) item) item \
               WHERE item.hit OR item.examined = $7 \
               ORDER BY item.tenant_id, item.created DESC, item.id DESC LIMIT {NEWEST}) found",
            shown = crate::access::files::shown_to_readers("item"),
            may_use = crate::access::media::may_use_sql(&ViewerFacts::of(editor), "$2"),
            media = media_predicate_qualified(),
        )))
        .bind([crate::tenant_scope::write_tenant()])
        .bind(editor.id)
        .bind(scans)
        .bind(words.trim())
        .bind(after.created)
        .bind(after.id)
        .bind(bound)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to search the media")?;
        Ok(merged(rows, bound))
    }

    /// The media items among `ids` that `viewer` may view, by id.
    async fn media_named(
        &self,
        viewer: &UserContext,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, MediaChoice>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        // Constant SQL: every value is bound.
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT item.id, item.title, {shown} AS shown FROM item \
             WHERE item.id = ANY($1) AND item.kind = {MEDIA_CODE} AND item.tenant_id = $2",
            shown = crate::access::files::shown_to_readers("item"),
        )))
        .bind(ids)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to read the media a field holds")?;
        let items = crate::models::Item::find_by_ids(&self.inner.pool, ids).await?;
        let viewable: std::collections::HashSet<Uuid> = self
            .filter_viewable(items, viewer, "view")
            .await
            .into_iter()
            .map(|item| item.id)
            .collect();
        Ok(rows
            .into_iter()
            .filter(|row| viewable.contains(&row.id))
            .map(|row| (row.id, row.into()))
            .collect())
    }

    /// The names of the media items `ids` that visitors are not shown, those
    /// `viewer` may view, in order.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn media_hidden_from_visitors(
        &self,
        viewer: &UserContext,
        ids: &[Uuid],
    ) -> Result<Vec<String>> {
        let named = self.media_named(viewer, ids).await?;
        Ok(ids
            .iter()
            .filter_map(|id| named.get(id))
            .filter(|choice| !choice.shown)
            .filter_map(|choice| choice.name.clone())
            .collect())
    }
}

impl From<Row> for MediaChoice {
    fn from(row: Row) -> Self {
        Self {
            id: row.id,
            name: Some(row.title),
            shown: row.shown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(scan: i64, created: i64, hit: bool, examined: i64) -> FoundRow {
        FoundRow {
            scan,
            id: Uuid::from_u128(created.unsigned_abs().into()),
            title: format!("{scan} {created}"),
            created,
            hit,
            examined,
            shown: true,
        }
    }

    fn times(found: &Found) -> Vec<u128> {
        found.media.iter().map(|m| m.id.as_u128()).collect()
    }

    #[test]
    fn a_place_reads_back_from_its_token() {
        let place = Place {
            created: 1_700_000_000,
            id: Uuid::from_u128(9),
        };
        assert_eq!(Place::parse(&place.token()), Some(place));
        for token in ["", "x", "9.9", "00000000-0000-0000-0000-000000000009.x"] {
            assert_eq!(Place::parse(token), None, "{token}");
        }
    }

    #[test]
    fn scans_that_ended_are_merged_and_nothing_is_older() {
        let found = merged(
            vec![row(1, 9, true, 1), row(1, 5, true, 2), row(2, 7, true, 1)],
            10,
        );
        assert_eq!(times(&found), [9, 7, 5]);
        assert_eq!(found.older, None);
    }

    /// The first scan stopped at 6, so what the second found at 3 may have a
    /// newer one before it that nobody has read: it waits for the next search.
    #[test]
    fn the_list_ends_where_the_first_scan_stopped() {
        let found = merged(
            vec![
                row(1, 9, true, 1),
                row(1, 6, false, 4),
                row(2, 7, true, 1),
                row(2, 3, true, 2),
            ],
            4,
        );
        assert_eq!(times(&found), [9, 7]);
        assert_eq!(found.older.map(|p| p.created), Some(6));
    }

    #[test]
    fn scans_that_end_with_a_full_list_say_there_may_be_more() {
        let half = NEWEST as i64 / 2;
        let rows = (0..half)
            .map(|n| row(1, 1000 - 2 * n, true, n + 1))
            .chain((0..half).map(|n| row(2, 999 - 2 * n, true, n + 1)))
            .collect();
        let found = merged(rows, 2500);
        assert_eq!(found.media.len(), NEWEST);
        assert_eq!(found.older.map(|p| p.created), Some(951));
    }

    #[test]
    fn a_full_page_goes_on_from_its_last_row() {
        let many = NEWEST as i64;
        let mut rows: Vec<FoundRow> = (0..many)
            .map(|n| row(1, 1000 - 2 * n, true, n + 1))
            .collect();
        rows.extend((0..many).map(|n| row(2, 999 - 2 * n, true, n + 1)));
        let found = merged(rows, 2500);
        assert_eq!(found.media.len(), NEWEST);
        assert_eq!(times(&found)[..3], [1000, 999, 998]);
        assert_eq!(found.older.map(|p| p.created), Some(951));
    }
}
