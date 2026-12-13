//! Background claims that take turns across blogs (BG66b).
//!
//! On a `host` mode install every blog shares one plugin queue, one timer
//! table and two outboxes. A claim that picks the oldest ready rows across the
//! install hands the whole worker to whichever blog queued most. A fair claim
//! instead visits the blogs that have ready rows in turn and takes at most
//! [`blog_cap`] of each blog's rows per claim, inside a claim of N rows
//! that is never more than N (the B371 guard).
//!
//! The turn is a row of `background_turn` per resource (a plugin queue, the
//! timers, an outbox): the blog the last claim ended on. The claim reads it and
//! moves it in one statement, so every server sees the same turn and a claim
//! costs no statement beyond the claim itself. Blogs with ready rows are found
//! with a loose index scan (one index probe per blog, never a read of a blog's
//! backlog), so a blog with 50,000 rows costs the same to skip as one with one.
//!
//! A single site install (`default` and `header` resolution) never calls any of
//! this: [`hosted`] is `false` and each service runs the claim it always ran.
//!
//! The `fair_claim!` macro writes the shared part of the statement. Its parameters are
//! fixed: `$1` the resource, `$2` how many blogs to visit, `$3` rows per blog,
//! `$4` rows in all, then whatever the caller's `ready` predicate binds from
//! `$5`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The most rows of one blog a claim takes while another blog has ready rows,
/// when `QUEUE_BLOG_CONCURRENCY_CAP` does not say otherwise.
///
/// Half of the queue's own cap of four: measured by the two blog scenario
/// (`docs/design/hosted-tenancy.md`, "Background fairness"), at 2 a flooding blog
/// still fills half of a claim and a second blog is served by the first claim
/// that reaches it; at 1 the flood's throughput halves for no extra bound.
pub const DEFAULT_BLOG_CAP: usize = 2;

static HOSTED: AtomicBool = AtomicBool::new(false);
static BLOG_CAP: AtomicUsize = AtomicUsize::new(DEFAULT_BLOG_CAP);

/// Turn fair claims on or off for this process. Called once at boot with
/// whether the install resolves blogs by host.
pub fn set_hosted(hosted: bool) {
    HOSTED.store(hosted, Ordering::SeqCst);
}

/// Whether claims take turns across blogs: the install is in `host` mode.
pub fn hosted() -> bool {
    HOSTED.load(Ordering::SeqCst)
}

/// Set the most rows of one blog a claim takes (at least one).
pub fn set_blog_cap(cap: usize) {
    BLOG_CAP.store(cap.max(1), Ordering::SeqCst);
}

/// The most rows of one blog a claim takes while other blogs have ready rows.
pub fn blog_cap() -> usize {
    BLOG_CAP.load(Ordering::SeqCst).max(1)
}

/// How a claim of `limit` rows is shared: how many blogs it visits and how
/// many rows of each. `(ring, cap)` with `ring * cap >= limit`.
pub fn shares(limit: usize) -> (i64, i64) {
    let limit = limit.max(1);
    // Never the whole claim for one blog when the claim has more than one slot:
    // a width-two queue visits two blogs of one row each, not one blog of two.
    let cap = blog_cap().min(limit.saturating_sub(1).max(1));
    (limit.div_ceil(cap) as i64, cap as i64)
}

/// The shares of a second claim that fills what the first left over, when the
/// blogs it visited had fewer ready rows than their share: one claim of `rest`
/// rows from the blogs next in turn.
pub fn fill(rest: usize) -> (i64, i64) {
    (rest as i64, rest as i64)
}

/// What a claim of `limit` rows does after a pass that took `got`: `None` when
/// the claim is done (nothing was ready, or it is full), else the rows still
/// wanted and their shares, for one more pass. A failed second pass is not an
/// error of the claim: the first pass already committed its leases, so the
/// caller returns those rows (see [`refill_failed`]).
pub fn plan_refill(limit: usize, got: usize) -> Option<(usize, (i64, i64))> {
    if got == 0 || got >= limit {
        return None;
    }
    let rest = limit - got;
    Some((rest, fill(rest)))
}

/// Note a refill pass that failed after the first pass had committed its rows.
pub fn refill_failed(resource: &str, error: &dyn std::fmt::Display) {
    tracing::warn!(resource, error = %error, "a fair claim's second pass failed; the first pass's rows are dispatched");
}

/// The statement of a fair claim (see the module docs for its parameters).
///
/// `table` is the table, `key` the expression naming a row's blog (an indexed
/// expression), `ready` the predicate of a claimable row, `order` how one
/// blog's rows are ordered, and `update` the closing `UPDATE ... FROM picked`
/// that takes the rows `picked(id)` names. `picked` is `MATERIALIZED`, so it
/// runs once and `LIMIT $4` holds: a claim of N takes at most N rows.
/// Postgres forbids a window function beside `FOR UPDATE`, so the blogs are
/// visited by the ring and each blog's share is taken by a locking select.
#[macro_export]
macro_rules! fair_claim {
    (
        table: $table:literal,
        key: $key:literal,
        ready: $ready:literal,
        order: $order:literal,
        update: $update:literal
    ) => {
        concat!(
            "WITH RECURSIVE ring(k, n, first) AS ( \
               SELECT s.k, 1, s.k FROM (SELECT COALESCE( \
                 (SELECT ",
            $key,
            " FROM ",
            $table,
            " WHERE ",
            $ready,
            " AND ",
            $key,
            " > COALESCE( \
                    (SELECT cursor FROM background_turn WHERE resource = $1 FOR UPDATE), \
                    '00000000-0000-0000-0000-000000000000'::uuid) \
                  ORDER BY ",
            $key,
            " LIMIT 1), \
                 (SELECT ",
            $key,
            " FROM ",
            $table,
            " WHERE ",
            $ready,
            " ORDER BY ",
            $key,
            " LIMIT 1) \
               ) AS k) s WHERE s.k IS NOT NULL \
               UNION ALL \
               SELECT nx.k, r.n + 1, r.first FROM ring r CROSS JOIN LATERAL (SELECT COALESCE( \
                 (SELECT ",
            $key,
            " FROM ",
            $table,
            " WHERE ",
            $ready,
            " AND ",
            $key,
            " > r.k \
                  ORDER BY ",
            $key,
            " LIMIT 1), \
                 (SELECT ",
            $key,
            " FROM ",
            $table,
            " WHERE ",
            $ready,
            " ORDER BY ",
            $key,
            " LIMIT 1) \
               ) AS k) nx \
               WHERE r.n < $2 AND nx.k IS NOT NULL AND nx.k <> r.first \
             ), \
             picked AS MATERIALIZED ( \
               SELECT p.id, r.k AS blog, r.n FROM ring r CROSS JOIN LATERAL ( \
                 SELECT id FROM ",
            $table,
            " WHERE ",
            $key,
            " = r.k AND ",
            $ready,
            " \
                 ORDER BY ",
            $order,
            " LIMIT $3 FOR UPDATE SKIP LOCKED \
               ) p ORDER BY r.n LIMIT $4 \
             ), \
             served AS ( \
               INSERT INTO background_turn (resource, cursor) \
               SELECT $1, blog FROM picked ORDER BY n DESC LIMIT 1 \
               ON CONFLICT (resource) DO UPDATE SET cursor = EXCLUDED.cursor, updated = now() \
             ) ",
            $update
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_of_n_visits_enough_blogs_to_fill_n() {
        set_blog_cap(2);
        assert_eq!(shares(4), (2, 2));
        assert_eq!(shares(1), (1, 1));
        assert_eq!(shares(5), (3, 2));
        // A width-two claim gives no blog both slots.
        assert_eq!(shares(2), (2, 1));
        assert_eq!(plan_refill(4, 3), Some((1, (1, 1))));
        assert_eq!(plan_refill(4, 0), None);
        assert_eq!(plan_refill(4, 4), None);
        set_blog_cap(DEFAULT_BLOG_CAP);
    }
}
