//! `tap_cron` on a `host` mode install: each blog's plugins run on the blog's
//! own scope, inside a time budget of their own (BG66b).
//!
//! Before this, one dispatch ran every plugin once for the install under a
//! single timeout, so a plugin that ran long stopped every plugin after it, and
//! on every blog. Now a tick visits the blogs one at a time. A blog gets at
//! most the per blog budget, then the tick moves on to the next. The tick as a
//! whole has a budget too: the blogs it had no time to reach are skipped, and
//! the next tick starts with them, then with the blogs that used their whole
//! budget, and only then the rest in order. A blog therefore runs at least
//! once in two ticks, provided the blogs a tick skips fit in the next tick.
//!
//! The ordering and the clock are here, with no database or plugin in them, so
//! the fairness bound is a unit test that counts ticks.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;

/// The most a blog's `tap_cron` handlers may take in one tick.
pub const BLOG_BUDGET: Duration = Duration::from_secs(30);

/// The time a tick spends starting blogs; below the whole tick timeout
/// (`tap_cron:TIMEOUT`), which stays as the last guard.
pub const TICK_BUDGET: Duration = Duration::from_secs(120);

/// What one tick did, blog by blog.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickOutcome {
    /// Blogs that finished inside their budget.
    pub finished: Vec<Uuid>,
    /// Blogs cut off at their budget (they did run).
    pub timed_out: Vec<Uuid>,
    /// Blogs the tick had no time left for (they did not run).
    pub skipped: Vec<Uuid>,
}

impl TickOutcome {
    /// Who goes first next tick: the blogs that did not run, then the blogs that
    /// ran out their budget.
    pub fn resume(&self) -> Vec<Uuid> {
        self.skipped
            .iter()
            .chain(self.timed_out.iter())
            .copied()
            .collect()
    }
}

/// `blogs` in the order a tick visits them: `resume` first (those still among
/// `blogs`), then the rest in their own order.
pub fn order(blogs: &[Uuid], resume: &[Uuid]) -> Vec<Uuid> {
    use std::collections::HashSet;
    let active: HashSet<Uuid> = blogs.iter().copied().collect();
    let mut placed: HashSet<Uuid> = HashSet::with_capacity(blogs.len());
    let mut ordered: Vec<Uuid> = Vec::with_capacity(blogs.len());
    for id in resume.iter().chain(blogs) {
        if active.contains(id) && placed.insert(*id) {
            ordered.push(*id);
        }
    }
    ordered
}

/// Run one tick: `run(blog)` for each blog in turn, each held to `per_blog`,
/// the whole to `tick`.
pub async fn run_tick<F, Fut>(
    blogs: Vec<Uuid>,
    per_blog: Duration,
    tick: Duration,
    mut run: F,
) -> TickOutcome
where
    F: FnMut(Uuid) -> Fut,
    Fut: Future<Output = ()>,
{
    let deadline = Instant::now() + tick;
    let mut outcome = TickOutcome::default();
    for blog in blogs {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            outcome.skipped.push(blog);
            continue;
        }
        let slice = per_blog.min(left);
        match tokio::time::timeout(slice, run(blog)).await {
            Ok(()) => outcome.finished.push(blog),
            Err(_) => outcome.timed_out.push(blog),
        }
    }
    outcome
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a poisoned lock in a test is a test failure
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn blog(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Blog 1 never finishes. Blog 2 runs in the same tick, and blog 1 goes
    /// first on the next. Counted in ticks, with a paused clock.
    #[tokio::test(start_paused = true)]
    async fn a_slow_blog_does_not_stop_the_next_blogs_tick() {
        let blogs = vec![blog(1), blog(2), blog(3)];
        let ran = Arc::new(Mutex::new(Vec::new()));
        let log = ran.clone();
        let first = run_tick(
            order(&blogs, &[]),
            Duration::from_secs(10),
            Duration::from_secs(100),
            move |b| {
                let log = log.clone();
                async move {
                    if b == blog(1) {
                        std::future::pending::<()>().await;
                    }
                    log.lock().expect("log").push(b);
                }
            },
        )
        .await;
        assert_eq!(first.timed_out, vec![blog(1)]);
        assert_eq!(first.finished, vec![blog(2), blog(3)]);
        assert_eq!(*ran.lock().expect("log"), vec![blog(2), blog(3)]);
        assert_eq!(order(&blogs, &first.resume())[0], blog(1));
    }

    /// With room for two blogs a tick, five blogs are all reached within three
    /// ticks, and a skipped blog is first on the tick after it was skipped.
    #[tokio::test(start_paused = true)]
    async fn a_skipped_blog_goes_first_on_the_next_tick() {
        let blogs: Vec<Uuid> = (1..=5).map(blog).collect();
        let mut resume: Vec<Uuid> = Vec::new();
        let mut seen: Vec<Uuid> = Vec::new();
        for _ in 0..3 {
            let outcome = run_tick(
                order(&blogs, &resume),
                Duration::from_secs(10),
                Duration::from_secs(20),
                |_| async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                },
            )
            .await;
            // Each blog took its whole 10 s without being cut off: it finished.
            seen.extend(outcome.finished.iter().chain(outcome.timed_out.iter()));
            if !resume.is_empty() {
                assert_eq!(outcome.finished[0], resume[0]);
            }
            resume = outcome.resume();
        }
        for b in &blogs {
            assert!(seen.contains(b), "{b} never ran in three ticks");
        }
    }

    #[test]
    fn order_drops_blogs_that_are_gone_and_keeps_the_rest() {
        let blogs = vec![blog(1), blog(2), blog(3)];
        assert_eq!(
            order(&blogs, &[blog(3), blog(9)]),
            vec![blog(3), blog(1), blog(2)]
        );
    }
}
