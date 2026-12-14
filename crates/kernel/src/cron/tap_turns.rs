//! `tap_cron` on a `host` mode install: each site's plugins run on the site's
//! own scope, inside a time budget of their own (BG66b).
//!
//! Before this, one dispatch ran every plugin once for the install under a
//! single timeout, so a plugin that ran long stopped every plugin after it, and
//! on every site. Now a tick visits the sites one at a time. A site gets at
//! most the per site budget, then the tick moves on to the next. The tick as a
//! whole has a budget too: the sites it had no time to reach are skipped, and
//! the next tick starts with them, then with the sites that used their whole
//! budget, and only then the rest in order. A site therefore runs at least
//! once in two ticks, provided the sites a tick skips fit in the next tick.
//!
//! The ordering and the clock are here, with no database or plugin in them, so
//! the fairness bound is a unit test that counts ticks.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;

/// The most a site's `tap_cron` handlers may take in one tick.
pub const SITE_BUDGET: Duration = Duration::from_secs(30);

/// The time a tick spends starting sites; below the whole tick timeout
/// (`tap_cron:TIMEOUT`), which stays as the last guard.
pub const TICK_BUDGET: Duration = Duration::from_secs(120);

/// What one tick did, site by site.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickOutcome {
    /// Sites that finished inside their budget.
    pub finished: Vec<Uuid>,
    /// Sites cut off at their budget (they did run).
    pub timed_out: Vec<Uuid>,
    /// Sites the tick had no time left for (they did not run).
    pub skipped: Vec<Uuid>,
}

impl TickOutcome {
    /// Who goes first next tick: the sites that did not run, then the sites that
    /// ran out their budget.
    pub fn resume(&self) -> Vec<Uuid> {
        self.skipped
            .iter()
            .chain(self.timed_out.iter())
            .copied()
            .collect()
    }
}

/// `sites` in the order a tick visits them: `resume` first (those still among
/// `sites`), then the rest in their own order.
pub fn order(sites: &[Uuid], resume: &[Uuid]) -> Vec<Uuid> {
    use std::collections::HashSet;
    let active: HashSet<Uuid> = sites.iter().copied().collect();
    let mut placed: HashSet<Uuid> = HashSet::with_capacity(sites.len());
    let mut ordered: Vec<Uuid> = Vec::with_capacity(sites.len());
    for id in resume.iter().chain(sites) {
        if active.contains(id) && placed.insert(*id) {
            ordered.push(*id);
        }
    }
    ordered
}

/// Run one tick: `run(site)` for each site in turn, each held to `per_site`,
/// the whole to `tick`.
pub async fn run_tick<F, Fut>(
    sites: Vec<Uuid>,
    per_site: Duration,
    tick: Duration,
    mut run: F,
) -> TickOutcome
where
    F: FnMut(Uuid) -> Fut,
    Fut: Future<Output = ()>,
{
    let deadline = Instant::now() + tick;
    let mut outcome = TickOutcome::default();
    for site in sites {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            outcome.skipped.push(site);
            continue;
        }
        let slice = per_site.min(left);
        match tokio::time::timeout(slice, run(site)).await {
            Ok(()) => outcome.finished.push(site),
            Err(_) => outcome.timed_out.push(site),
        }
    }
    outcome
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a poisoned lock in a test is a test failure
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn site(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Site 1 never finishes. Site 2 runs in the same tick, and site 1 goes
    /// first on the next. Counted in ticks, with a paused clock.
    #[tokio::test(start_paused = true)]
    async fn a_slow_site_does_not_stop_the_next_sites_tick() {
        let sites = vec![site(1), site(2), site(3)];
        let ran = Arc::new(Mutex::new(Vec::new()));
        let log = ran.clone();
        let first = run_tick(
            order(&sites, &[]),
            Duration::from_secs(10),
            Duration::from_secs(100),
            move |b| {
                let log = log.clone();
                async move {
                    if b == site(1) {
                        std::future::pending::<()>().await;
                    }
                    log.lock().expect("log").push(b);
                }
            },
        )
        .await;
        assert_eq!(first.timed_out, vec![site(1)]);
        assert_eq!(first.finished, vec![site(2), site(3)]);
        assert_eq!(*ran.lock().expect("log"), vec![site(2), site(3)]);
        assert_eq!(order(&sites, &first.resume())[0], site(1));
    }

    /// With room for two sites a tick, five sites are all reached within three
    /// ticks, and a skipped site is first on the tick after it was skipped.
    #[tokio::test(start_paused = true)]
    async fn a_skipped_site_goes_first_on_the_next_tick() {
        let sites: Vec<Uuid> = (1..=5).map(site).collect();
        let mut resume: Vec<Uuid> = Vec::new();
        let mut seen: Vec<Uuid> = Vec::new();
        for _ in 0..3 {
            let outcome = run_tick(
                order(&sites, &resume),
                Duration::from_secs(10),
                Duration::from_secs(20),
                |_| async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                },
            )
            .await;
            // Each site took its whole 10 s without being cut off: it finished.
            seen.extend(outcome.finished.iter().chain(outcome.timed_out.iter()));
            if !resume.is_empty() {
                assert_eq!(outcome.finished[0], resume[0]);
            }
            resume = outcome.resume();
        }
        for b in &sites {
            assert!(seen.contains(b), "{b} never ran in three ticks");
        }
    }

    #[test]
    fn order_drops_sites_that_are_gone_and_keeps_the_rest() {
        let sites = vec![site(1), site(2), site(3)];
        assert_eq!(
            order(&sites, &[site(3), site(9)]),
            vec![site(3), site(1), site(2)]
        );
    }
}
