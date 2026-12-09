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
//! Without help, page N can only be placed by counting the visible rows
//! before it, and one request counts at most `max_scan` candidates. A page
//! whose start lies beyond that is reached through a [`PageAnchor`]: a fact
//! a previous page learned ("this many visible rows lie before this
//! position"), carried in its pager links, from which the next request scans
//! on. A page asked for by number alone, past the scan, is capped rather
//! than guessed.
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

/// A fact a previous request learned about the candidates: exactly
/// `visible_before` visible rows lie before position `offset`, and the
/// candidate at `offset - 1` is `guard`.
///
/// The guard is checked before the anchor is used: if that candidate is no
/// longer where it was (rows were added, removed or reordered since), the
/// anchor is dropped and the page is planned from the first candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageAnchor {
    /// Visible rows before `offset`.
    pub visible_before: u64,
    /// A candidate position, greater than zero.
    pub offset: u64,
    /// The id of the candidate at `offset - 1`.
    pub guard: Uuid,
}

impl PageAnchor {
    /// The anchor as a `page_at` link parameter, bound to `fingerprint`
    /// (see [`query_fingerprint`]).
    pub(crate) fn to_token(self, fingerprint: &str) -> String {
        format!(
            "{}.{}.{}.{}",
            self.visible_before,
            self.offset,
            self.guard.simple(),
            fingerprint
        )
    }

    /// The anchor a `page_at` parameter names, if it parses and was made
    /// for the query with `fingerprint`. Anything else is no anchor.
    pub(crate) fn from_token(token: &str, fingerprint: &str) -> Option<Self> {
        let mut parts = token.split('.');
        let visible_before = parts.next()?.parse().ok()?;
        let offset = parts.next()?.parse().ok()?;
        let guard = Uuid::parse_str(parts.next()?).ok()?;
        let made_for = parts.next()?;
        if parts.next().is_some() || made_for != fingerprint || offset == 0 {
            return None;
        }
        Some(Self {
            visible_before,
            offset,
            guard,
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
    /// Whether the page is short of its size because a bound stopped the
    /// read, not because the candidates ran out.
    pub capped: bool,
    /// The request a "next" link makes, if the pager offers one. Its page is
    /// this page's successor, or this page again when the scan ran out of
    /// budget before reaching this page's first row (the link then counts on
    /// from where the scan stopped).
    pub next: Option<PageRequest>,
    /// Anchors for the pages around this one that this request learned, for
    /// the pager's other links. Page 1 never needs one.
    pub anchors: BTreeMap<u32, PageAnchor>,
}

/// The paging decisions for one request, fed step by step.
///
/// The caller asks [`Self::guard_check`] for the one candidate whose id
/// confirms the request's anchor and reports it with
/// [`Self::confirm_guard`]; runs [`Self::count_scan`] and reports each
/// scanned candidate with [`Self::record_count_scan`]; then loops: while
/// [`Self::next_window`] names a window, fetch it, and for each row in order
/// stop when [`Self::page_full`], else decide it and [`Self::offer`] the
/// answer, keeping the row when the offer is taken; then
/// [`Self::end_window`]. [`Self::outcome`] gives the pager's numbers.
#[derive(Debug, Clone)]
pub(crate) struct PagePlanner {
    page: u32,
    per_page: u32,
    page_size: u64,
    cfg: GatherAccessConfig,
    anchor: Option<PageAnchor>,
    // The counting scan.
    scan: Window,
    backward: bool,
    scan_ids: Vec<Uuid>,
    visible_positions: Vec<u64>,
    base: u64,
    scan_exhausted: bool,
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
        Self {
            page: request.page.max(1),
            per_page,
            page_size: u64::from(per_page.max(1)),
            cfg,
            anchor: request.anchor.filter(|a| a.offset > 0),
            scan: Window {
                offset: 0,
                limit: 0,
            },
            backward: false,
            scan_ids: Vec::new(),
            visible_positions: Vec::new(),
            base: 0,
            scan_exhausted: false,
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

    /// The visible rows before this page's first.
    fn first_visible(&self) -> u64 {
        u64::from(self.page - 1) * self.page_size
    }

    /// The position of the candidate whose id confirms the anchor, if the
    /// request carries one.
    pub(crate) fn guard_check(&self) -> Option<u64> {
        self.anchor.map(|a| a.offset - 1)
    }

    /// The id found at [`Self::guard_check`]'s position, `None` when there
    /// is no candidate there. Anything but the anchor's guard drops it.
    pub(crate) fn confirm_guard(&mut self, found: Option<Uuid>) {
        if self.anchor.map(|a| a.guard) != found {
            self.anchor = None;
        }
    }

    /// The counting scan: the candidates whose access columns are read and
    /// decided. From the first candidate without an anchor; from the anchor
    /// when the page lies after it; up to the anchor when the page lies
    /// before it. Never more than `max_scan` candidates.
    pub(crate) fn count_scan(&mut self) -> Window {
        let max_scan = u64::from(self.cfg.max_scan);
        let first = self.first_visible();
        self.scan = match self.anchor {
            None => Window {
                offset: 0,
                limit: max_scan,
            },
            Some(a) if first >= a.visible_before => Window {
                offset: a.offset,
                limit: max_scan,
            },
            Some(a) => {
                self.backward = true;
                let offset = a.offset.saturating_sub(max_scan);
                Window {
                    offset,
                    limit: a.offset - offset,
                }
            }
        };
        self.scan
    }

    /// Take the counting scan's answers, in the order it returned them.
    pub(crate) fn record_count_scan(&mut self, scanned: &[Candidate]) {
        let offset = self.scan.offset;
        self.scan_ids = scanned.iter().map(|c| c.id).collect();
        self.visible_positions = scanned
            .iter()
            .enumerate()
            .filter(|(_, c)| c.visible)
            .map(|(i, _)| offset + i as u64)
            .collect();
        let count = self.visible_positions.len() as u64;
        let got = scanned.len() as u64;
        match self.anchor {
            None => self.base = 0,
            Some(a) if !self.backward => self.base = a.visible_before,
            // A scan that reached the first candidate counts from zero
            // whatever the anchor said.
            Some(_) if offset == 0 => self.base = 0,
            Some(a) => self.base = a.visible_before.saturating_sub(count),
        }
        // Only a forward scan that came back short has seen the last
        // candidate.
        self.scan_exhausted = !self.backward && got < self.scan.limit;
        let first = self.first_visible();
        self.start = first
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.visible_positions.get(i).copied());
    }

    /// The next window of whole rows to fetch, or `None` when the page is
    /// read.
    pub(crate) fn next_window(&mut self) -> Option<Window> {
        let max_scan = u64::from(self.cfg.max_scan);
        let start = self.start?;
        if self.kept >= self.page_size
            || self.scanned >= max_scan
            || self.round >= self.cfg.max_backfill_rounds
            || self.exhausted
        {
            return None;
        }
        self.round += 1;
        self.cursor = start + self.scanned;
        // The first window reads as far as the scan already knows the page
        // runs: to its last row when the scan saw it, else to the end of
        // the scan. Later windows grow geometrically past that.
        let mut limit = self.window;
        if self.round == 1 {
            limit = limit.max(self.known_span(start));
        }
        Some(Window {
            offset: self.cursor,
            limit: limit.min(max_scan - self.scanned),
        })
    }

    /// How many candidates from `start` the counting scan already accounts
    /// for on this page's behalf: up to and including the page's last row
    /// when the scan saw it, else up to the scan's end.
    fn known_span(&self, start: u64) -> u64 {
        let last = (self.first_visible() + self.page_size - 1)
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.visible_positions.get(i).copied());
        let end = match last {
            Some(position) => position + 1,
            None => self.scan.offset + self.scan_ids.len() as u64,
        };
        end.saturating_sub(start)
    }

    /// Whether the page has all its rows: stop deciding the window's rows.
    pub(crate) fn page_full(&self) -> bool {
        self.kept >= self.page_size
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

    /// The id of the candidate at `position`, when this request knows it.
    fn id_at(&self, position: u64) -> Option<Uuid> {
        if let Some(i) = position.checked_sub(self.scan.offset)
            && let Some(id) = usize::try_from(i).ok().and_then(|i| self.scan_ids.get(i))
        {
            return Some(*id);
        }
        match self.anchor {
            Some(a) if a.offset - 1 == position => Some(a.guard),
            _ => None,
        }
    }

    /// The anchor at a visible row the scan saw: the rows before it are
    /// `visible_before`, and it sits at `position`.
    fn anchor_at(&self, visible_before: u64, position: u64) -> Option<PageAnchor> {
        let guard = self.id_at(position.checked_sub(1)?)?;
        Some(PageAnchor {
            visible_before,
            offset: position,
            guard,
        })
    }

    /// Whether a bare `?page=q` link would find page `q`'s first row: this
    /// request saw it within the first `max_scan` candidates, where a scan
    /// from the first candidate reaches. Such a link needs no anchor, so a
    /// listing within the scan keeps the addresses it always had.
    fn plain_link_reaches(&self, q: u32) -> bool {
        let first = u64::from(q.max(1) - 1) * self.page_size;
        first
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.visible_positions.get(i).copied())
            .is_some_and(|position| position < u64::from(self.cfg.max_scan))
    }

    /// The pager's numbers for this request.
    pub(crate) fn outcome(&self) -> PageOutcome {
        let count = self.visible_positions.len() as u64;
        let total = self.base + count;
        let total_is_lower_bound = !self.scan_exhausted;
        let capped = match self.start {
            Some(_) => self.kept < self.page_size && !self.exhausted,
            None => !self.scan_exhausted,
        };

        let next = if let (true, Some((position, id))) = (self.page_full(), self.last_kept) {
            let more = total_is_lower_bound || self.visible_positions.iter().any(|p| *p > position);
            let following = self.page.saturating_add(1);
            more.then(|| {
                if self.plain_link_reaches(following) {
                    PageRequest::page(following)
                } else {
                    PageRequest::anchored(
                        following,
                        PageAnchor {
                            visible_before: u64::from(self.page) * self.page_size,
                            offset: position + 1,
                            guard: id,
                        },
                    )
                }
            })
        } else if self.start.is_none() && capped && !self.backward && !self.scan_ids.is_empty() {
            // The budget ran out before this page's first row: count on from
            // where the scan stopped.
            let reached = self.scan.offset + self.scan_ids.len() as u64;
            self.anchor_at(total, reached)
                .map(|a| PageRequest::anchored(self.page, a))
        } else {
            None
        };

        // The pages around this one: those whose first row the scan saw, and
        // those before this one, counted back from its first row.
        let mut anchors = BTreeMap::new();
        let low = self.page.saturating_sub(ANCHOR_SPAN).max(2);
        let high = self.page.saturating_add(ANCHOR_SPAN);
        for q in low..=high {
            let first = u64::from(q - 1) * self.page_size;
            let seen = first
                .checked_sub(self.base)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| self.visible_positions.get(i).copied());
            if self.plain_link_reaches(q) {
                continue;
            }
            let anchor = match seen {
                Some(position) => self.anchor_at(first, position),
                None if q < self.page => self
                    .start
                    .filter(|start| *start > u64::from(self.cfg.max_scan))
                    .and_then(|start| self.anchor_at(self.first_visible(), start)),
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
        {
            anchors.entry(*page).or_insert(*anchor);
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
    let mut planner = PagePlanner::new(request, per_page, cfg);
    if let Some(position) = planner.guard_check() {
        let found = fetch(
            candidates,
            Window {
                offset: position,
                limit: 1,
            },
        )
        .first()
        .map(|c| c.id);
        planner.confirm_guard(found);
    }
    let scan = planner.count_scan();
    planner.record_count_scan(fetch(candidates, scan));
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
    let size = per_page.max(1) as usize;
    let start = (page.saturating_sub(1) as usize).saturating_mul(size);
    let ids = visible.iter().skip(start).take(size).copied().collect();
    (ids, visible.len() as u64)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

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
    /// of it in order), and its total is the reference's (or, labelled a
    /// lower bound, at most that).
    fn assert_page(
        cands: &[Candidate],
        request: &PageRequest,
        per_page: u32,
        cfg: GatherAccessConfig,
    ) -> PlannedPage {
        let page = request.page;
        let got = plan_page(cands, request, per_page, cfg);
        let (want, want_total) = filter_then_paginate(cands, page, per_page);
        if got.outcome.capped {
            assert!(
                is_subsequence(&got.ids, &want),
                "page {page} ({:?}) capped but holds rows of another page: got {:?}, want {:?}",
                request.anchor,
                got.ids,
                want
            );
        } else {
            assert_eq!(got.ids, want, "page {page} ({:?})", request.anchor);
        }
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
        got
    }

    /// Every property, for one candidate list, page size and set of bounds.
    fn check(cands: &[Candidate], per_page: u32, cfg: GatherAccessConfig) {
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        let size = per_page.max(1) as usize;
        let last = visible.len().div_ceil(size).max(1) as u32;

        // Each page, asked for by number, from 1 to past the last.
        for page in 1..=last + 2 {
            assert_page(cands, &PageRequest::page(page), per_page, cfg);
        }

        // A reader who starts at page 1 and follows "next" sees every visible
        // row exactly once, in order, unless a page on the way was capped
        // short (rather than sent on to look further for its first row).
        // Every other link a page offers holds as well.
        let mut seen: Vec<Uuid> = Vec::new();
        let mut request = PageRequest::page(1);
        let mut lost = false;
        for step in 0..=cands.len() + 2 {
            let got = assert_page(cands, &request, per_page, cfg);
            seen.extend(&got.ids);
            if step < 5 || step % 50 == 0 {
                for (q, anchor) in &got.outcome.anchors {
                    assert_page(cands, &PageRequest::anchored(*q, *anchor), per_page, cfg);
                }
            }
            let retry = got
                .outcome
                .next
                .as_ref()
                .is_some_and(|next| next.page == request.page);
            lost |= got.outcome.capped && !retry;
            match got.outcome.next {
                Some(next) => request = next,
                None => break,
            }
        }
        if lost {
            assert!(is_subsequence(&seen, &visible), "walk repeats a row");
        } else {
            assert_eq!(seen, visible, "walk");
        }
    }

    fn cases() -> u32 {
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(cases()))]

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

    /// The prompt's example: 10 a page, every other row visible, 2,000 rows.
    /// Page 51 must hold visible rows 500 to 509, not rows already shown.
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

    #[test]
    fn everything_fits_in_one_scan() {
        let cands = candidates(500, 40, true, 7);
        for per_page in [1, 3, 10, 25, 100] {
            check(&cands, per_page, GatherAccessConfig::default());
        }
    }

    /// A token names its anchor only for the query it was made for.
    #[test]
    fn a_token_round_trips_for_its_own_query_only() {
        let anchor = PageAnchor {
            visible_before: 500,
            offset: 1001,
            guard: Uuid::from_u128(77),
        };
        let mine = query_fingerprint("SELECT 1", Uuid::nil());
        let theirs = query_fingerprint("SELECT 1", Uuid::from_u128(1));
        assert_ne!(mine, theirs, "the viewer is part of the fingerprint");
        let token = anchor.to_token(&mine);
        assert_eq!(PageAnchor::from_token(&token, &mine), Some(anchor));
        assert_eq!(PageAnchor::from_token(&token, &theirs), None);
        assert_eq!(PageAnchor::from_token("1.0.x.y", &mine), None);
        assert_eq!(PageAnchor::from_token("garbage", &mine), None);
        assert_eq!(PageAnchor::from_token(&format!("{token}.1"), &mine), None);
    }

    /// An anchor whose guard row moved is not used: the page is planned
    /// from the first candidate, and is still right.
    #[test]
    fn a_stale_anchor_is_ignored() {
        let cands = candidates(3000, 50, false, 11);
        // Page 3 starts at the 21st visible row; anchor it there, then move
        // the guard as an edit would.
        let position = cands
            .iter()
            .enumerate()
            .filter(|(_, c)| c.visible)
            .nth(20)
            .map(|(i, _)| i as u64)
            .unwrap();
        let anchor = PageAnchor {
            visible_before: 20,
            offset: position,
            guard: cands[position as usize - 1].id,
        };
        let good = plan_page(
            &cands,
            &PageRequest::anchored(3, anchor),
            10,
            GatherAccessConfig::default(),
        );
        assert_eq!(good.ids, filter_then_paginate(&cands, 3, 10).0);
        // A stale anchor that lies about the count would misplace the page
        // if it were believed.
        let stale = PageAnchor {
            visible_before: 0,
            guard: Uuid::from_u128(999_999),
            ..anchor
        };
        let got = plan_page(
            &cands,
            &PageRequest::anchored(3, stale),
            10,
            GatherAccessConfig::default(),
        );
        assert_eq!(got.ids, filter_then_paginate(&cands, 3, 10).0);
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
