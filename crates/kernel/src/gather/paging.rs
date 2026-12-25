//! Which candidate rows make up page N of an access checked gather.
//!
//! An Item gather cannot ask `check_access` of every row in SQL, so it reads
//! candidates in rank order and decides each in Rust. Every paging decision
//! that follows (where page N starts among the candidates, how many rows each
//! fetch asks for, which rows the page keeps, the `total` the pager shows and
//! whether the result is capped) is made here, by [`PagePlanner`], from inputs
//! only. `GatherService::fetch_access_filtered` drives the planner with SQL
//! and `check_access`; [`plan_page`] drives the same planner over an in memory
//! candidate list, which is what the property tests below exercise against
//! [`filter_then_paginate`], the definition of a correct page.
//!
//! One request decides at most `max_scan` candidates: those its counting
//! scan reads. Page N can only be placed by counting the visible rows before
//! it, so a page whose rows lie beyond one scan is reached through a
//! [`PageAnchor`], a fact an earlier page learned and handed to its pager
//! links. A page asked for by number alone, past the scan, is capped rather
//! than guessed, and a page whose rows run past its scan is shown in part
//! with a link that continues it.
//!
//! The guarantee is in `docs/design/Design-Query-Engine.md`, "Paging
//! guarantee".

use super::access::GatherAccessConfig;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

/// How many pages either side of the current one get an anchor in the
/// outcome: the pager links that many around the page it shows.
const ANCHOR_SPAN: u32 = 3;

/// One candidate row, in rank order: its item id and whether `check_access`
/// lets the viewer see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// The item's id.
    pub id: Uuid,
    /// Whether the viewer may see it.
    pub visible: bool,
}

/// A range of candidate positions, in rank order, for SQL to fetch: `OFFSET
/// offset LIMIT limit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    /// The first position fetched.
    pub offset: u64,
    /// How many positions are fetched, at most.
    pub limit: u64,
}

/// A fact an earlier request learned about the candidates, from which a page
/// is counted: `guard` is the `visible_before`-th row the viewer can see (none
/// when `visible_before` is zero), and the `skip` candidates after it (or
/// after the start, with no guard) are rows the viewer cannot see.
///
/// It names nothing the viewer could not already read: its guard is a row
/// the viewer sees (checked again when it is used), its count is of such
/// rows, and `skip` is always a whole number of scans, so it says no more
/// than a capped page does. Where the guard now stands is looked up, never
/// taken from the request; a guard no longer among the candidates, or no
/// longer visible, drops the anchor and the page is counted from the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageAnchor {
    /// Visible rows up to and including the guard.
    pub visible_before: u64,
    /// The last of those rows; `None` exactly when `visible_before` is zero.
    pub guard: Option<Uuid>,
    /// Candidates after the guard already known to be hidden.
    pub skip: u64,
}

impl PageAnchor {
    /// The anchor as a `page_at` link parameter, bound to `fingerprint`
    /// (see [`query_fingerprint`]).
    pub(crate) fn to_token(self, fingerprint: &str) -> String {
        let guard = self
            .guard
            .map_or_else(|| "-".to_string(), |g| g.simple().to_string());
        format!(
            "{}.{}.{}.{}",
            self.visible_before, guard, self.skip, fingerprint
        )
    }

    /// The anchor a `page_at` parameter names, if it parses, is consistent
    /// and was made for the query with `fingerprint`. Anything else is no
    /// anchor.
    pub(crate) fn from_token(token: &str, fingerprint: &str) -> Option<Self> {
        let mut parts = token.split('.');
        let visible_before: u64 = parts.next()?.parse().ok()?;
        let guard = match parts.next()? {
            "-" => None,
            g => Some(Uuid::parse_str(g).ok()?),
        };
        let skip: u64 = parts.next()?.parse().ok()?;
        let made_for = parts.next()?;
        if parts.next().is_some()
            || made_for != fingerprint
            || (visible_before == 0) != guard.is_none()
        {
            return None;
        }
        Some(Self {
            visible_before,
            guard,
            skip,
        })
    }
}

/// A short digest of one query as one viewer runs it, so an anchor made for
/// one listing (or one viewer) is never applied to another.
pub(crate) fn query_fingerprint(query_sql: &str, viewer: Uuid) -> String {
    let mut hasher = Sha256::new();
    hasher.update(query_sql.as_bytes());
    hasher.update(viewer.as_bytes());
    hex::encode(&hasher.finalize()[..6])
}

/// What a reader asked for: a page number, and the anchor its link carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageRequest {
    /// The page, from 1.
    pub page: u32,
    /// Where to count from, if the link knew.
    pub anchor: Option<PageAnchor>,
}

impl PageRequest {
    /// Page `page`, as a bare `?page=` link asks for it.
    pub(crate) fn page(page: u32) -> Self {
        Self { page, anchor: None }
    }

    /// Page `page`, counted from `anchor`.
    pub(crate) fn anchored(page: u32, anchor: PageAnchor) -> Self {
        Self {
            page,
            anchor: Some(anchor),
        }
    }
}

/// What the planner decided once the page is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageOutcome {
    /// The count the pager shows.
    pub total: u64,
    /// Whether `total` is only a lower bound: the scan stopped at its cap
    /// before the candidates ran out.
    pub total_is_lower_bound: bool,
    /// Whether the page is short of its rows because the scan's bound
    /// stopped the read, not because the candidates ran out.
    pub capped: bool,
    /// The request a "next" link makes, if the pager offers one: the next
    /// page, or this page again when it is capped (counting on from where
    /// this request stopped, so the rest of the page follows).
    pub next: Option<PageRequest>,
    /// Anchors for the pages around this one that this request learned, for
    /// the pager's other links, the next page's included. A page a bare
    /// `?page=` link reaches gets none.
    pub anchors: BTreeMap<u32, PageAnchor>,
}

/// The paging decisions for one request, fed step by step.
///
/// The caller asks [`Self::guard_lookup`] for the guard whose position and
/// visibility confirm the request's anchor and reports them with
/// [`Self::confirm_guard`]; runs [`Self::count_scan`] and hands each scanned
/// candidate to [`Self::record_count_scan`]; then loops: while
/// [`Self::next_window`] names a window, fetch it, and for each row in order
/// stop when [`Self::page_full`], else decide it and [`Self::offer`] the
/// answer, keeping the row when the offer is taken; then
/// [`Self::end_window`]. [`Self::outcome`] gives the pager's numbers.
#[derive(Debug, Clone)]
pub(crate) struct PagePlanner {
    page: u32,
    page_size: u64,
    /// Visible rows before the first page ([`Self::after`]).
    skipped: u64,
    cfg: GatherAccessConfig,
    anchor: Option<PageAnchor>,
    /// Where the anchor's counting starts: just after its guard and skip.
    anchor_offset: u64,
    // The counting scan.
    scan: Window,
    backward: bool,
    scanned_rows: Vec<Candidate>,
    visible_positions: Vec<u64>,
    base: u64,
    scan_exhausted: bool,
    /// The first visible row this request shows: the page's first, or for a
    /// page continued from an anchor inside it, the first not yet shown.
    want_from: u64,
    start: Option<u64>,
    // The windows.
    kept: u64,
    scanned: u64,
    round: u32,
    window: u64,
    exhausted: bool,
    cursor: u64,
    last_kept: Option<(u64, Uuid)>,
}

impl PagePlanner {
    /// Plan `request` with `per_page` rows a page under `cfg`'s bounds.
    pub(crate) fn new(request: &PageRequest, per_page: u32, cfg: GatherAccessConfig) -> Self {
        // An anchor at the very start says nothing.
        let anchor = request
            .anchor
            .filter(|a| a.visible_before > 0 || a.skip > 0);
        Self {
            page: request.page.max(1),
            page_size: u64::from(per_page.max(1)),
            skipped: 0,
            cfg,
            anchor,
            anchor_offset: anchor.filter(|a| a.guard.is_none()).map_or(0, |a| a.skip),
            scan: Window {
                offset: 0,
                limit: 0,
            },
            backward: false,
            scanned_rows: Vec::new(),
            visible_positions: Vec::new(),
            base: 0,
            scan_exhausted: false,
            want_from: 0,
            start: None,
            kept: 0,
            scanned: 0,
            round: 0,
            window: u64::from(per_page.max(1)) * u64::from(cfg.fetch_factor),
            exhausted: false,
            cursor: 0,
            last_kept: None,
        }
    }

    /// The first page begins after `rows` visible rows, which no page shows (a
    /// display's `offset`). Every count below, the outcome's total and the
    /// anchors' among them, still counts from the very first visible row.
    #[must_use]
    pub(crate) fn after(mut self, rows: u64) -> Self {
        self.skipped = rows;
        self
    }

    /// The visible rows before page `page`'s first.
    fn before_page(&self, page: u32) -> u64 {
        (u64::from(page.max(1)) - 1)
            .saturating_mul(self.page_size)
            .saturating_add(self.skipped)
    }

    /// The visible rows before this page's first.
    fn first_visible(&self) -> u64 {
        self.before_page(self.page)
    }

    /// The visible rows up to and including this page's last.
    fn end_visible(&self) -> u64 {
        self.first_visible().saturating_add(self.page_size)
    }

    /// The guard whose position and visibility must be looked up before the
    /// anchor is used, if the request's anchor has one.
    pub(crate) fn guard_lookup(&self) -> Option<Uuid> {
        self.anchor.and_then(|a| a.guard)
    }

    /// Where [`Self::guard_lookup`]'s row stands among the candidates and
    /// whether the viewer may see it, `None` when it is not among them. Only
    /// a visible guard keeps the anchor.
    pub(crate) fn confirm_guard(&mut self, found: Option<(u64, bool)>) {
        match (self.anchor, found) {
            (Some(a), Some((position, true))) => self.anchor_offset = position + 1 + a.skip,
            _ => self.anchor = None,
        }
    }

    /// The counting scan: the candidates whose access columns are read and
    /// decided. From the first candidate without an anchor; from the anchor
    /// when this page's rows lie after its guard; up to the anchor when they
    /// lie before it. Never more than `max_scan` candidates.
    pub(crate) fn count_scan(&mut self) -> Window {
        let max_scan = u64::from(self.cfg.max_scan);
        let end = self.end_visible();
        self.scan = match self.anchor {
            None => Window {
                offset: 0,
                limit: max_scan,
            },
            Some(a) if a.visible_before < end => Window {
                offset: self.anchor_offset,
                limit: max_scan,
            },
            Some(_) => {
                self.backward = true;
                let offset = self.anchor_offset.saturating_sub(max_scan);
                Window {
                    offset,
                    limit: self.anchor_offset - offset,
                }
            }
        };
        self.scan
    }

    /// Take the counting scan's answers, in the order it returned them.
    pub(crate) fn record_count_scan(&mut self, scanned: Vec<Candidate>) {
        let offset = self.scan.offset;
        self.visible_positions = scanned
            .iter()
            .enumerate()
            .filter(|(_, c)| c.visible)
            .map(|(i, _)| offset + i as u64)
            .collect();
        let count = self.visible_positions.len() as u64;
        let got = scanned.len() as u64;
        self.scanned_rows = scanned;
        self.base = match self.anchor {
            None => 0,
            Some(a) if !self.backward => a.visible_before,
            // A scan that reached the first candidate counts from zero
            // whatever the anchor said.
            Some(_) if offset == 0 => 0,
            Some(a) => a.visible_before.saturating_sub(count),
        };
        // Only a forward scan that came back short has seen the last
        // candidate.
        self.scan_exhausted = !self.backward && got < self.scan.limit;
        self.want_from = self.first_visible().max(self.base);
        self.start = if self.want_from < self.end_visible() {
            self.visible_at(self.want_from)
        } else {
            None
        };
    }

    /// The position of the visible row with `index` visible rows before it,
    /// when the scan saw it.
    fn visible_at(&self, index: u64) -> Option<u64> {
        index
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.visible_positions.get(i).copied())
    }

    /// One past the last candidate the counting scan read.
    fn scan_end(&self) -> u64 {
        self.scan.offset + self.scanned_rows.len() as u64
    }

    /// How many visible rows this request still owes the page.
    fn need(&self) -> u64 {
        self.end_visible().saturating_sub(self.want_from)
    }

    /// The next window of whole rows to fetch, or `None` when the page is
    /// read. Windows stay inside the counting scan: no request decides a
    /// candidate the scan did not read.
    pub(crate) fn next_window(&mut self) -> Option<Window> {
        let start = self.start?;
        let cursor = start + self.scanned;
        let scan_end = self.scan_end();
        if self.page_full()
            || cursor >= scan_end
            || self.round >= self.cfg.max_backfill_rounds
            || self.exhausted
        {
            return None;
        }
        self.round += 1;
        self.cursor = cursor;
        // The first window reads as far as the scan already knows the page
        // runs: to its last row when the scan saw it, else to the scan's
        // end. Later windows grow geometrically.
        let mut limit = self.window;
        if self.round == 1 {
            let last = self
                .visible_at(self.end_visible() - 1)
                .map_or(scan_end, |p| p + 1);
            limit = limit.max(last.saturating_sub(cursor));
        }
        Some(Window {
            offset: cursor,
            limit: limit.min(scan_end - cursor),
        })
    }

    /// Whether the page has all its rows: stop deciding the window's rows.
    pub(crate) fn page_full(&self) -> bool {
        self.kept >= self.need()
    }

    /// Offer the window's next row, `id`, decided; `true` keeps it.
    pub(crate) fn offer(&mut self, id: Uuid, visible: bool) -> bool {
        let position = self.cursor;
        self.cursor += 1;
        if visible && !self.page_full() {
            self.kept += 1;
            self.last_kept = Some((position, id));
            true
        } else {
            false
        }
    }

    /// The window asked for `asked` rows and SQL returned `got`.
    pub(crate) fn end_window(&mut self, asked: u64, got: u64) {
        self.scanned += got;
        if got < asked {
            self.exhausted = true;
        }
        self.window = self.window.saturating_mul(2);
    }

    /// The anchor whose guard is the `visible_before`-th visible row, when
    /// this request knows that row.
    fn anchor_for(&self, visible_before: u64) -> Option<PageAnchor> {
        if visible_before == 0 {
            return None;
        }
        if let Some(position) = self.visible_at(visible_before - 1) {
            let i = usize::try_from(position - self.scan.offset).ok()?;
            return Some(PageAnchor {
                visible_before,
                guard: Some(self.scanned_rows.get(i)?.id),
                skip: 0,
            });
        }
        // The rows the scan began after: the request's own anchor.
        match self.anchor {
            Some(a) if !self.backward && visible_before == self.base => Some(a),
            _ => None,
        }
    }

    /// Whether a bare `?page=q` link would find page `q`'s first row: this
    /// request saw it within the first `max_scan` candidates, where a scan
    /// from the first candidate reaches. Such a link needs no anchor, so a
    /// listing within the scan keeps the addresses it always had.
    fn plain_link_reaches(&self, q: u32) -> bool {
        q <= 1
            || self
                .visible_at(self.before_page(q))
                .is_some_and(|position| position < u64::from(self.cfg.max_scan))
    }

    /// The pager's numbers for this request.
    pub(crate) fn outcome(&self) -> PageOutcome {
        let count = self.visible_positions.len() as u64;
        let total = self.base + count;
        let total_is_lower_bound = !self.scan_exhausted;
        let reached_end = self
            .start
            .is_some_and(|start| start + self.scanned >= self.scan_end());
        let capped = match self.start {
            Some(_) => {
                !self.page_full() && !self.exhausted && !(self.scan_exhausted && reached_end)
            }
            None => !self.scan_exhausted && self.need() > 0,
        };

        let next = if self.start.is_some() && self.page_full() {
            match self.last_kept {
                Some((position, id)) => {
                    let more = total_is_lower_bound
                        || self.visible_positions.iter().any(|p| *p > position);
                    let following = self.page.saturating_add(1);
                    more.then(|| {
                        if self.plain_link_reaches(following) {
                            PageRequest::page(following)
                        } else {
                            PageRequest::anchored(
                                following,
                                PageAnchor {
                                    visible_before: self.end_visible(),
                                    guard: Some(id),
                                    skip: 0,
                                },
                            )
                        }
                    })
                }
                None => None,
            }
        } else if capped && !self.backward {
            // The rest of this page, counted on from where this request
            // stopped: after its last row shown, after the last visible row
            // the scan saw, or, when the scan saw none, past the whole scan.
            let shown = self.want_from + self.kept;
            let anchor = match (self.last_kept, self.start, self.visible_positions.last()) {
                (Some((_, id)), _, _) => Some(PageAnchor {
                    visible_before: shown,
                    guard: Some(id),
                    skip: 0,
                }),
                // Found its first row but kept none: nothing to count on from.
                (None, Some(_), _) => None,
                (None, None, Some(_)) => self.anchor_for(total),
                (None, None, None) if !self.scanned_rows.is_empty() => {
                    let (guard, skip) = match self.anchor {
                        Some(a) => (a.guard, a.skip),
                        None => (None, 0),
                    };
                    Some(PageAnchor {
                        visible_before: self.base,
                        guard,
                        skip: skip + self.scanned_rows.len() as u64,
                    })
                }
                (None, None, None) => None,
            };
            anchor.map(|a| PageRequest::anchored(self.page, a))
        } else {
            None
        };

        // The pages around this one: those whose first row the scan saw, and
        // those before this one, counted back from its first row.
        let mut anchors = BTreeMap::new();
        let low = self.page.saturating_sub(ANCHOR_SPAN).max(2);
        let high = self.page.saturating_add(ANCHOR_SPAN);
        for q in low..=high {
            if q == self.page || self.plain_link_reaches(q) {
                continue;
            }
            let first = self.before_page(q);
            let anchor = match self.anchor_for(first) {
                Some(anchor) => Some(anchor),
                None if q < self.page => self
                    .start
                    .filter(|start| *start > u64::from(self.cfg.max_scan))
                    .and_then(|_| self.anchor_for(self.first_visible())),
                None => None,
            };
            if let Some(anchor) = anchor {
                anchors.insert(q, anchor);
            }
        }
        if let Some(PageRequest {
            page,
            anchor: Some(anchor),
        }) = &next
            && *page != self.page
        {
            anchors.insert(*page, *anchor);
        }

        PageOutcome {
            total,
            total_is_lower_bound,
            capped,
            next,
            anchors,
        }
    }
}

/// A page planned over an in memory candidate list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedPage {
    /// The ids on the page, in order.
    pub ids: Vec<Uuid>,
    /// The pager's numbers.
    pub outcome: PageOutcome,
}

/// Rows `window` names of `candidates`, as SQL's `OFFSET`/`LIMIT` returns
/// them.
fn fetch(candidates: &[Candidate], window: Window) -> &[Candidate] {
    let start = usize::try_from(window.offset)
        .unwrap_or(usize::MAX)
        .min(candidates.len());
    let end = start
        .saturating_add(usize::try_from(window.limit).unwrap_or(usize::MAX))
        .min(candidates.len());
    &candidates[start..end]
}

/// Plan `request` over `candidates`, driving [`PagePlanner`] exactly as
/// `fetch_access_filtered` does with SQL.
pub(crate) fn plan_page(
    candidates: &[Candidate],
    request: &PageRequest,
    per_page: u32,
    cfg: GatherAccessConfig,
) -> PlannedPage {
    drive(candidates, PagePlanner::new(request, per_page, cfg))
}

/// Run `planner` over `candidates`.
fn drive(candidates: &[Candidate], mut planner: PagePlanner) -> PlannedPage {
    if let Some(guard) = planner.guard_lookup() {
        let found = candidates
            .iter()
            .position(|c| c.id == guard)
            .map(|p| (p as u64, candidates[p].visible));
        planner.confirm_guard(found);
    }
    let scan = planner.count_scan();
    planner.record_count_scan(fetch(candidates, scan).to_vec());
    let mut ids = Vec::new();
    while let Some(window) = planner.next_window() {
        let batch = fetch(candidates, window);
        for row in batch {
            if planner.page_full() {
                break;
            }
            if planner.offer(row.id, row.visible) {
                ids.push(row.id);
            }
        }
        planner.end_window(window.limit, batch.len() as u64);
    }
    PlannedPage {
        ids,
        outcome: planner.outcome(),
    }
}

/// The definition of a correct page: drop every row the viewer cannot see,
/// then take page `page`. Returns the page's ids and the visible count.
pub(crate) fn filter_then_paginate(
    candidates: &[Candidate],
    page: u32,
    per_page: u32,
) -> (Vec<Uuid>, u64) {
    let visible: Vec<Uuid> = candidates
        .iter()
        .filter(|c| c.visible)
        .map(|c| c.id)
        .collect();
    (page_of(&visible, page, per_page), visible.len() as u64)
}

/// Page `page` of rows already filtered.
fn page_of(visible: &[Uuid], page: u32, per_page: u32) -> Vec<Uuid> {
    let size = per_page.max(1) as usize;
    let start = (page.saturating_sub(1) as usize).saturating_mul(size);
    visible.iter().skip(start).take(size).copied().collect()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;

    /// `n` candidates with ids 1..=n, visible at `rate` percent, either each
    /// row on its own (`clustered` false) or in runs of up to 200 rows that
    /// share one answer, from a small deterministic generator seeded by
    /// `seed`.
    fn candidates(n: usize, rate: u32, clustered: bool, seed: u64) -> Vec<Candidate> {
        let mut state = seed | 1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let visible = (next() % 100) < u64::from(rate);
            let run = if clustered {
                1 + (next() % 200) as usize
            } else {
                1
            };
            for _ in 0..run.min(n - out.len()) {
                out.push(Candidate {
                    id: Uuid::from_u128(out.len() as u128 + 1),
                    visible,
                });
            }
        }
        out
    }

    fn small_bounds() -> GatherAccessConfig {
        GatherAccessConfig {
            fetch_factor: 2,
            max_scan: 60,
            max_backfill_rounds: 3,
            semantic_search_max: 500,
        }
    }

    /// Whether `part` is `whole` with some rows left out, in order.
    fn is_subsequence(part: &[Uuid], whole: &[Uuid]) -> bool {
        let mut rest = whole.iter();
        part.iter().all(|id| rest.any(|w| w == id))
    }

    /// The page `request` plans is the reference's page (or, capped, a part
    /// of it in order), its total is the reference's (or, labelled a lower
    /// bound, at most that), and every anchor it hands out names only what
    /// the viewer may see. `visible` is the candidates the viewer sees, in
    /// order: [`filter_then_paginate`]'s filter, done once.
    fn assert_page(
        cands: &[Candidate],
        visible: &[Uuid],
        request: &PageRequest,
        per_page: u32,
        cfg: GatherAccessConfig,
    ) -> PlannedPage {
        let page = request.page;
        let got = plan_page(cands, request, per_page, cfg);
        let want = page_of(visible, page, per_page);
        if got.outcome.capped {
            assert!(
                is_subsequence(&got.ids, &want),
                "page {page} ({:?}) capped but holds rows of another page: got {:?}, want {:?}",
                request.anchor,
                got.ids,
                want
            );
        } else if request
            .anchor
            .is_some_and(|a| a.visible_before > (u64::from(page) - 1) * u64::from(per_page.max(1)))
        {
            // The rest of a page continued from inside it.
            assert!(
                want.ends_with(&got.ids),
                "page {page} continued: got {:?}, want {:?}",
                got.ids,
                want
            );
        } else {
            assert_eq!(got.ids, want, "page {page} ({:?})", request.anchor);
        }
        let want_total = visible.len() as u64;
        if got.outcome.total_is_lower_bound {
            assert!(got.outcome.total <= want_total, "page {page} total");
        } else {
            assert_eq!(got.outcome.total, want_total, "page {page} total");
        }
        // Fewer candidates than one scan reads: the scan sees the last one.
        // (With exactly `max_scan`, it cannot know none follows.)
        if cands.len() < cfg.max_scan as usize && request.anchor.is_none() {
            assert!(!got.outcome.total_is_lower_bound, "page {page}");
            assert!(!got.outcome.capped, "page {page}");
        }
        let handed_out = got
            .outcome
            .anchors
            .values()
            .chain(got.outcome.next.iter().filter_map(|n| n.anchor.as_ref()));
        for anchor in handed_out {
            if let Some(guard) = anchor.guard {
                // The guard's place among the visible rows is
                // `visible_before`: with ids unique (`check` asserts it),
                // the row at that place being the guard says so without
                // searching `visible` for every anchor of every page.
                let at = usize::try_from(anchor.visible_before)
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| visible.get(i));
                assert_eq!(
                    at,
                    Some(&guard),
                    "an anchor's guard is the visible row it counts to: {anchor:?}"
                );
            } else {
                assert_eq!(anchor.visible_before, 0, "{anchor:?}");
            }
            assert_eq!(
                anchor.skip % u64::from(cfg.max_scan),
                0,
                "an anchor skips whole scans only: {anchor:?}"
            );
        }
        got
    }

    /// Every property, for one candidate list, page size and set of bounds.
    fn check(cands: &[Candidate], per_page: u32, cfg: GatherAccessConfig) {
        let unique: HashSet<Uuid> = cands.iter().map(|c| c.id).collect();
        assert_eq!(unique.len(), cands.len(), "candidate ids are unique");
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        let size = per_page.max(1) as usize;
        let last = visible.len().div_ceil(size).max(1) as u32;

        // Each page, asked for by number, from 1 to past the last.
        for page in 1..=last + 2 {
            assert_page(cands, &visible, &PageRequest::page(page), per_page, cfg);
        }

        // A reader who starts at page 1 and follows "next" sees every visible
        // row exactly once, in order, and the walk ends. Every other link
        // each page offers holds as well. Neighbouring pages offer mostly the
        // same links, and `plan_page` is a function of its inputs, so each
        // distinct link is checked once: checking it again would plan the
        // same page and assert the same things.
        let mut seen: Vec<Uuid> = Vec::new();
        let mut checked: HashSet<(u32, u64, Option<Uuid>, u64)> = HashSet::new();
        let mut request = PageRequest::page(1);
        let mut ended = false;
        for _ in 0..=2 * (cands.len() + 2) {
            let got = assert_page(cands, &visible, &request, per_page, cfg);
            seen.extend(&got.ids);
            for (q, anchor) in &got.outcome.anchors {
                if checked.insert((*q, anchor.visible_before, anchor.guard, anchor.skip)) {
                    assert_page(
                        cands,
                        &visible,
                        &PageRequest::anchored(*q, *anchor),
                        per_page,
                        cfg,
                    );
                }
            }
            match got.outcome.next {
                Some(next) => request = next,
                None => {
                    ended = true;
                    break;
                }
            }
        }
        assert!(ended, "the walk ends");
        assert_eq!(seen, visible, "walk");
    }

    fn cases() -> u32 {
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    }

    /// A listing whose first rows another listing shows: its pages, followed
    /// link by link, are every visible row after those, once and in order,
    /// however far past one scan they run.
    fn assert_pages_after(cands: &[Candidate], skipped: usize, per_page: u32) {
        let cfg = GatherAccessConfig {
            max_backfill_rounds: 20,
            ..small_bounds()
        };
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        let mut request = PageRequest::page(1);
        let mut shown = Vec::new();
        for _ in 0..=cands.len() * 2 {
            let planner = PagePlanner::new(&request, per_page, cfg).after(skipped as u64);
            let got = drive(cands, planner);
            shown.extend(got.ids);
            assert!(got.outcome.total <= visible.len() as u64);
            match got.outcome.next {
                Some(next) => request = next,
                None => {
                    assert_eq!(shown, visible[skipped.min(visible.len())..]);
                    return;
                }
            }
        }
        panic!("the links never end");
    }

    #[test]
    fn pages_after_skipped_rows_reach_every_row() {
        // One scan is 60 candidates: 250 rows run through several.
        assert_pages_after(&candidates(250, 100, false, 1), 3, 8);
        assert_pages_after(&candidates(250, 40, true, 7), 70, 8);
        assert_pages_after(&candidates(5, 100, false, 1), 9, 8);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(cases()))]

        /// Rows skipped before the first page change nothing but where it
        /// begins.
        #[test]
        fn pages_after_any_skipped_rows_reach_every_row(
            n in 0usize..300,
            rate in 0u32..=100,
            clustered: bool,
            seed: u64,
            skipped in 0usize..150,
            per_page in 1u32..12,
        ) {
            assert_pages_after(&candidates(n, rate, clustered, seed), skipped, per_page);
        }

        /// The planner's page is the reference's page, under the default
        /// bounds and under small ones that put most lists past the cap.
        #[test]
        fn a_page_is_filter_then_paginate(
            n in 0usize..=5000,
            rate in prop_oneof![Just(0u32), Just(100u32), 0u32..=100],
            clustered in any::<bool>(),
            seed in any::<u64>(),
            per_page in 1u32..=100,
            small in any::<bool>(),
        ) {
            let cands = candidates(n, rate, clustered, seed);
            let cfg = if small { small_bounds() } else { GatherAccessConfig::default() };
            check(&cands, per_page, cfg);
        }
    }

    /// 10 a page, every other row visible, 2,000 rows. Page 51 must hold
    /// visible rows 500 to 509, not rows already shown.
    #[test]
    fn page_past_the_scan_cap_does_not_repeat_an_earlier_page() {
        let cands: Vec<Candidate> = (0..2000u128)
            .map(|i| Candidate {
                id: Uuid::from_u128(i + 1),
                visible: i % 2 == 0,
            })
            .collect();
        check(&cands, 10, GatherAccessConfig::default());
    }

    /// Two visible rows a whole scan apart, two a page: the first page shows
    /// the first and is capped, and its link carries the reader on to the
    /// second.
    #[test]
    fn a_page_cut_short_by_the_scan_continues() {
        let cands: Vec<Candidate> = (0..1500u128)
            .map(|i| Candidate {
                id: Uuid::from_u128(i + 1),
                visible: i == 0 || i == 1000,
            })
            .collect();
        let cfg = GatherAccessConfig::default();
        let first = plan_page(&cands, &PageRequest::page(1), 2, cfg);
        assert_eq!(first.ids, vec![Uuid::from_u128(1)]);
        assert!(first.outcome.capped);
        let next = first.outcome.next.expect("a capped page links on");
        assert_eq!(next.page, 1, "the rest of page 1");
        let rest = plan_page(&cands, &next, 2, cfg);
        assert_eq!(rest.ids, vec![Uuid::from_u128(1001)]);
        check(&cands, 2, cfg);
    }

    #[test]
    fn everything_fits_in_one_scan() {
        let cands = candidates(500, 40, true, 7);
        for per_page in [1, 3, 10, 25, 100] {
            check(&cands, per_page, GatherAccessConfig::default());
        }
    }

    /// A token names its anchor only for the query it was made for, and
    /// only when it is consistent.
    #[test]
    fn a_token_round_trips_for_its_own_query_only() {
        let anchor = PageAnchor {
            visible_before: 500,
            guard: Some(Uuid::from_u128(77)),
            skip: 0,
        };
        let mine = query_fingerprint("SELECT 1", Uuid::nil());
        let theirs = query_fingerprint("SELECT 1", Uuid::from_u128(1));
        assert_ne!(mine, theirs, "the viewer is part of the fingerprint");
        let token = anchor.to_token(&mine);
        assert_eq!(PageAnchor::from_token(&token, &mine), Some(anchor));
        assert_eq!(PageAnchor::from_token(&token, &theirs), None);
        let skipping = PageAnchor {
            visible_before: 0,
            guard: None,
            skip: 1000,
        };
        assert_eq!(
            PageAnchor::from_token(&skipping.to_token(&mine), &mine),
            Some(skipping)
        );
        assert_eq!(
            PageAnchor::from_token(&format!("3.-.0.{mine}"), &mine),
            None
        );
        assert_eq!(PageAnchor::from_token("garbage", &mine), None);
        assert_eq!(PageAnchor::from_token(&format!("{token}.1"), &mine), None);
    }

    /// An anchor whose guard the viewer cannot see, or which is no longer a
    /// candidate, is not used: the page is planned from the first candidate,
    /// and is still right.
    #[test]
    fn an_anchor_with_a_bad_guard_is_ignored() {
        let cands = candidates(3000, 50, false, 11);
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        let want = page_of(&visible, 3, 10);
        let good = PageAnchor {
            visible_before: 20,
            guard: Some(visible[19]),
            skip: 0,
        };
        let got = plan_page(
            &cands,
            &PageRequest::anchored(3, good),
            10,
            GatherAccessConfig::default(),
        );
        assert_eq!(got.ids, want);
        let hidden = cands.iter().find(|c| !c.visible).unwrap().id;
        for guard in [hidden, Uuid::from_u128(999_999)] {
            // A count that would misplace the page if it were believed.
            let bad = PageAnchor {
                visible_before: 7,
                guard: Some(guard),
                skip: 0,
            };
            let got = plan_page(
                &cands,
                &PageRequest::anchored(3, bad),
                10,
                GatherAccessConfig::default(),
            );
            assert_eq!(got.ids, want, "{guard}");
        }
    }

    #[test]
    fn the_reference_drops_then_pages() {
        let cands = candidates(30, 50, false, 3);
        let (page, total) = filter_then_paginate(&cands, 2, 4);
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        assert_eq!(total, visible.len() as u64);
        assert_eq!(page, visible[4..8.min(visible.len())].to_vec());
    }
}
