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
//! The guarantee is in `docs/design/Design-Query-Engine.md`, "Paging
//! guarantee".

use super::access::GatherAccessConfig;
use uuid::Uuid;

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

/// What a reader asked for: a page number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageRequest {
    /// The page, from 1.
    pub page: u32,
}

impl PageRequest {
    /// Page `page`, as a bare `?page=` link asks for it.
    pub(crate) fn page(page: u32) -> Self {
        Self { page }
    }
}

/// What the planner decided once the page is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageOutcome {
    /// The count the pager shows.
    pub total: u64,
    /// Whether `total` is only a lower bound: the scan stopped at its cap.
    pub total_is_lower_bound: bool,
    /// Whether the page is short of its size because a bound stopped the
    /// read, not because the candidates ran out.
    pub capped: bool,
    /// The request a "next" link makes, if the pager offers one.
    pub next: Option<PageRequest>,
}

/// The paging decisions for one request, fed step by step.
///
/// The caller runs [`Self::count_scan`], reports each scanned candidate's
/// visibility with [`Self::record_count_scan`], then loops: while
/// [`Self::next_window`] names a window, fetch it, and for each row in order
/// stop when [`Self::page_full`], else decide it and [`Self::offer`] the
/// answer, keeping the row when the offer is taken; then
/// [`Self::end_window`]. [`Self::outcome`] gives the pager's numbers.
#[derive(Debug, Clone)]
pub(crate) struct PagePlanner {
    page: u32,
    per_page: u32,
    page_size: usize,
    cfg: GatherAccessConfig,
    visible_total: u64,
    base_offset: u64,
    kept: usize,
    scanned: u64,
    round: u32,
    window: u64,
    exhausted: bool,
}

impl PagePlanner {
    /// Plan `request` with `per_page` rows a page under `cfg`'s bounds.
    pub(crate) fn new(request: &PageRequest, per_page: u32, cfg: GatherAccessConfig) -> Self {
        Self {
            page: request.page,
            per_page,
            page_size: per_page.max(1) as usize,
            cfg,
            visible_total: 0,
            base_offset: 0,
            kept: 0,
            scanned: 0,
            round: 0,
            window: u64::from(per_page.max(1)) * u64::from(cfg.fetch_factor),
            exhausted: false,
        }
    }

    /// The counting scan: the candidates whose access columns are read and
    /// decided to count what the viewer can see.
    pub(crate) fn count_scan(&self) -> Window {
        Window {
            offset: 0,
            limit: u64::from(self.cfg.max_scan),
        }
    }

    /// Take the counting scan's answers, in the order it returned them.
    pub(crate) fn record_count_scan(&mut self, scanned: &[Candidate]) {
        let visible_positions: Vec<u64> = scanned
            .iter()
            .enumerate()
            .filter(|(_, c)| c.visible)
            .map(|(position, _)| position as u64)
            .collect();
        self.visible_total = visible_positions.len() as u64;
        let first_visible = (self.page.saturating_sub(1) as usize) * self.page_size;
        self.base_offset = visible_positions
            .get(first_visible)
            .copied()
            .unwrap_or((self.page.saturating_sub(1) as u64) * self.per_page as u64);
    }

    /// The next window of whole rows to fetch, or `None` when the page is
    /// read.
    pub(crate) fn next_window(&mut self) -> Option<Window> {
        let max_scan = u64::from(self.cfg.max_scan);
        if self.kept >= self.page_size
            || self.scanned >= max_scan
            || self.round >= self.cfg.max_backfill_rounds
            || self.exhausted
        {
            return None;
        }
        self.round += 1;
        Some(Window {
            offset: self.base_offset + self.scanned,
            limit: self.window.min(max_scan - self.scanned),
        })
    }

    /// Whether the page has all its rows: stop deciding the window's rows.
    pub(crate) fn page_full(&self) -> bool {
        self.kept >= self.page_size
    }

    /// Offer the next row of the window, decided; `true` keeps it.
    pub(crate) fn offer(&mut self, visible: bool) -> bool {
        if visible && !self.page_full() {
            self.kept += 1;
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

    /// The pager's numbers for this request.
    pub(crate) fn outcome(&self) -> PageOutcome {
        let total_pages = if self.per_page > 0 {
            self.visible_total.div_ceil(u64::from(self.per_page))
        } else {
            1
        };
        PageOutcome {
            total: self.visible_total,
            total_is_lower_bound: false,
            capped: self.kept < self.page_size && !self.exhausted,
            next: (u64::from(self.page) < total_pages)
                .then(|| PageRequest::page(self.page.saturating_add(1))),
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
    planner.record_count_scan(fetch(candidates, planner.count_scan()));
    let mut ids = Vec::new();
    while let Some(window) = planner.next_window() {
        let batch = fetch(candidates, window);
        for row in batch {
            if planner.page_full() {
                break;
            }
            if planner.offer(row.visible) {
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

    /// Every property, for one candidate list, page size and set of bounds.
    fn check(cands: &[Candidate], per_page: u32, cfg: GatherAccessConfig) {
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        let size = per_page.max(1) as usize;
        let last = visible.len().div_ceil(size).max(1) as u32;
        let everything_scanned = cands.len() <= cfg.max_scan as usize;

        // Each page, asked for by number, from 1 to past the last.
        for page in 1..=last + 2 {
            let got = plan_page(cands, &PageRequest::page(page), per_page, cfg);
            let (want, want_total) = filter_then_paginate(cands, page, per_page);
            if got.outcome.capped {
                assert!(
                    is_subsequence(&got.ids, &want),
                    "page {page} capped but holds rows of another page: got {:?}, want {:?}",
                    got.ids,
                    want
                );
            } else {
                assert_eq!(got.ids, want, "page {page} of {last}");
            }
            if got.outcome.total_is_lower_bound {
                assert!(got.outcome.total <= want_total, "page {page} total");
            } else {
                assert_eq!(got.outcome.total, want_total, "page {page} total");
            }
            if everything_scanned {
                assert!(!got.outcome.total_is_lower_bound, "page {page}");
            }
        }

        // A reader who starts at page 1 and follows "next" sees every visible
        // row exactly once, in order, unless a page on the way was capped.
        let mut seen: Vec<Uuid> = Vec::new();
        let mut request = PageRequest::page(1);
        let mut any_capped = false;
        for _ in 0..=cands.len() + 2 {
            let got = plan_page(cands, &request, per_page, cfg);
            seen.extend(&got.ids);
            any_capped |= got.outcome.capped;
            match got.outcome.next {
                Some(next) => request = next,
                None => break,
            }
        }
        if any_capped {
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

    #[test]
    fn the_reference_drops_then_pages() {
        let cands = candidates(30, 50, false, 3);
        let (page, total) = filter_then_paginate(&cands, 2, 4);
        let visible: Vec<Uuid> = cands.iter().filter(|c| c.visible).map(|c| c.id).collect();
        assert_eq!(total, visible.len() as u64);
        assert_eq!(page, visible[4..8.min(visible.len())].to_vec());
    }
}
