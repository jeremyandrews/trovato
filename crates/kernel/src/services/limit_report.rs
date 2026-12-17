//! The network administrator's limit report (BG66c).
//!
//! Which sites keep meeting their limits: every site with a limit event
//! ([`crate::services::limit_events`]) in the last seven days, busiest in the
//! last 24 hours first, with each kind's count over the hour in progress, the
//! last 24 hours and the last seven days, the limits the site has now (its
//! own marked), how full its share of each cache is on the server asking, and
//! the command that changes its limits. A site that met a limit in at least
//! [`ALWAYS_HOURS`] of the last 24 hours is marked as always triggering.
//!
//! Shown at `/admin/network/limits` ([`crate::routes::admin_network`]) and
//! printed by `trovato site limits --report` ([`to_text`]); both build their
//! rows with [`build`]. The counts come from Redis in one pipeline; the
//! names and limits from the in-memory tenant directory. No SQL.

use std::collections::HashMap;

use serde::Serialize;
use uuid::Uuid;

use crate::cache::site_share::{SharePolicy, share_of};
use crate::middleware::path_alias::EXACT_ALIAS_CAPACITY;
use crate::middleware::{RateLimitConfig, TenantDirectory};
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::services::limit_events::{self, LimitKind};
use crate::services::redirect::MAX_CACHE_ENTRIES;

/// The hours of the last 24 a site met a limit in for it to be marked as
/// always triggering.
pub const ALWAYS_HOURS: usize = 20;

/// The hourly buckets the report reads: seven days.
pub const REPORT_HOURS: u32 = 7 * 24;

/// One kind's counts over the hour in progress, the last 24 hours and the
/// last seven days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct KindCounts {
    /// The limit's name ([`LimitKind::as_str`]).
    pub kind: &'static str,
    /// In the hour in progress.
    pub hour: u64,
    /// In the hour in progress and the 23 before it.
    pub day: u64,
    /// In the hour in progress and the 167 before it.
    pub week: u64,
}

/// A limit a site has now, and whether it is the site's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Limit {
    /// A count a minute, or a share as a percentage.
    pub value: u32,
    /// Set for the site by the operator, rather than the install wide one.
    pub own: bool,
}

/// How full a site's share of one cache is on the server asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CacheFill {
    /// The entries the site holds.
    pub held: u64,
    /// The most it may hold.
    pub share: u64,
}

/// One site's row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportRow {
    /// The site's id (the network's own for the network host).
    pub site: Uuid,
    /// Its machine name, `default` for the network, or its id when it has
    /// no domain any more.
    pub machine_name: String,
    /// Its name.
    pub name: String,
    /// Each kind's counts, in [`LimitKind::ALL`]'s order.
    pub counts: Vec<KindCounts>,
    /// Every kind's events in the last 24 hours, the sort key.
    pub day_total: u64,
    /// The hours of the last 24 it met any limit in.
    pub hours_triggered: usize,
    /// Whether that is at least [`ALWAYS_HOURS`].
    pub always_triggering: bool,
    /// Its request budget, a minute; `None` for the network, which has none.
    pub requests: Option<Limit>,
    /// Its write budget, a minute; `None` for the network.
    pub writes: Option<Limit>,
    /// Its share of each cache, a percentage.
    pub cache_share: Limit,
    /// Its fill of the redirect cache on the server asking; `None` from the
    /// command line, which serves nothing.
    pub redirect_fill: Option<CacheFill>,
    /// Its fill of the exact alias cache on the server asking.
    pub alias_fill: Option<CacheFill>,
    /// The command that changes its limits, with the values it has now.
    pub command: String,
}

/// What a report is built from besides the counts.
pub struct Inputs<'a> {
    /// The routed sites' names and own limits.
    pub directory: &'a TenantDirectory,
    /// The install wide budgets.
    pub config: &'a RateLimitConfig,
    /// The share policy now.
    pub policy: &'a SharePolicy,
    /// Each site's (redirect, alias) cache fill on this server, when the
    /// report is built by a server.
    pub fill: Option<&'a (dyn Fn(Uuid) -> (CacheFill, CacheFill) + Sync)>,
}

/// Read the last seven days of hourly buckets up to `now` and build the
/// rows: one pipeline to Redis, nothing else.
///
/// # Errors
///
/// When Redis cannot be read.
pub async fn build(
    redis: &redis::Client,
    inputs: &Inputs<'_>,
    now: i64,
) -> anyhow::Result<Vec<ReportRow>> {
    let hourly = limit_events::hourly(redis, now, REPORT_HOURS).await?;
    Ok(rows_from(&hourly, inputs))
}

/// The rows for `hourly` (index 0 the hour in progress), sorted by events in
/// the last 24 hours, then the last seven days, then machine name.
pub fn rows_from(
    hourly: &[HashMap<(Uuid, LimitKind), u64>],
    inputs: &Inputs<'_>,
) -> Vec<ReportRow> {
    let mut per_site: HashMap<Uuid, (HashMap<LimitKind, KindCounts>, usize)> = HashMap::new();
    for (back, bucket) in hourly.iter().enumerate() {
        let mut met_this_hour: Vec<Uuid> = Vec::new();
        for ((site, kind), n) in bucket {
            if *n == 0 {
                continue;
            }
            let (counts, _) = per_site.entry(*site).or_default();
            let counts = counts.entry(*kind).or_insert(KindCounts {
                kind: kind.as_str(),
                ..KindCounts::default()
            });
            counts.week += n;
            if back < 24 {
                counts.day += n;
                met_this_hour.push(*site);
            }
            if back == 0 {
                counts.hour += n;
            }
        }
        met_this_hour.sort_unstable();
        met_this_hour.dedup();
        for site in met_this_hour {
            if let Some((_, hours)) = per_site.get_mut(&site) {
                *hours += 1;
            }
        }
    }
    let mut rows: Vec<ReportRow> = per_site
        .into_iter()
        .map(|(site, (counts, hours))| row(site, &counts, hours, inputs))
        .collect();
    rows.sort_by(|a, b| {
        b.day_total
            .cmp(&a.day_total)
            .then_with(|| week_total(b).cmp(&week_total(a)))
            .then_with(|| a.machine_name.cmp(&b.machine_name))
    });
    rows
}

fn week_total(row: &ReportRow) -> u64 {
    row.counts.iter().map(|c| c.week).sum()
}

fn row(
    site: Uuid,
    counts: &HashMap<LimitKind, KindCounts>,
    hours_triggered: usize,
    inputs: &Inputs<'_>,
) -> ReportRow {
    let counts: Vec<KindCounts> = LimitKind::ALL
        .iter()
        .map(|kind| {
            counts.get(kind).copied().unwrap_or(KindCounts {
                kind: kind.as_str(),
                ..KindCounts::default()
            })
        })
        .collect();
    let network = site == DEFAULT_TENANT_ID;
    let (machine_name, name) = if network {
        ("default".to_string(), "The network".to_string())
    } else {
        match inputs.directory.site(site) {
            Some(context) => (context.machine_name.to_string(), context.name.to_string()),
            None => (site.to_string(), "(no domain)".to_string()),
        }
    };
    let own = inputs.directory.rate_limits_of(site);
    let budget = |own: Option<u32>, default: u32| Limit {
        value: own.filter(|n| *n >= 1).unwrap_or(default),
        own: own.is_some_and(|n| n >= 1),
    };
    let (requests, writes) = if network {
        (None, None)
    } else {
        (
            Some(budget(own.requests, inputs.config.site.0)),
            Some(budget(own.writes, inputs.config.site_writes.0)),
        )
    };
    let own_share = inputs.policy.own_percent(site);
    let cache_share = Limit {
        value: u32::from(inputs.policy.percent_of(site)),
        own: own_share.is_some(),
    };
    let (redirect_fill, alias_fill) = match inputs.fill {
        Some(fill) => {
            let (redirect, alias) = fill(site);
            (Some(redirect), Some(alias))
        }
        None => (None, None),
    };
    let command = match (requests, writes) {
        (Some(requests), Some(writes)) => format!(
            "trovato site limits {machine_name} --requests {} --writes {} --cache-share {}",
            requests.value, writes.value, cache_share.value
        ),
        _ => format!(
            "trovato site limits {machine_name} --cache-share {}",
            cache_share.value
        ),
    };
    ReportRow {
        site,
        machine_name,
        name,
        day_total: counts.iter().map(|c| c.day).sum(),
        counts,
        hours_triggered,
        always_triggering: hours_triggered >= ALWAYS_HOURS,
        requests,
        writes,
        cache_share,
        redirect_fill,
        alias_fill,
        command,
    }
}

/// The fill of `site`'s shares of the redirect cache (when the server has
/// one) and the exact alias cache on this server.
pub fn fill_here(
    redirects: Option<&crate::services::redirect::RedirectCache>,
    site: Uuid,
    policy: &SharePolicy,
) -> (CacheFill, CacheFill) {
    let redirect = match redirects {
        Some(cache) => CacheFill {
            held: cache.held(Some(site)),
            share: cache.share_for(Some(site)),
        },
        None => CacheFill {
            held: 0,
            share: share_of(MAX_CACHE_ENTRIES as u64, policy.percent_of(site)),
        },
    };
    let (held, share) = crate::middleware::path_alias::exact_alias_fill(site);
    (redirect, CacheFill { held, share })
}

/// The share of each cache a percentage comes to, for a row printed with
/// no server's fill: (redirect, alias).
fn shares_of(percent: u32) -> (u64, u64) {
    let percent = u8::try_from(percent).unwrap_or(100);
    (
        share_of(MAX_CACHE_ENTRIES as u64, percent),
        share_of(EXACT_ALIAS_CAPACITY, percent),
    )
}

/// The rows as plain text, one tab separated line each under a header, in
/// the page's order and with its columns: the site, each kind's counts as
/// `hour/day/week`, the limits (requests and writes a minute, the share as a
/// percentage, `(own)` marking the site's own), each cache's
/// fill (`held/share`, or `-/share` from the command line), the always
/// triggering mark and the command.
pub fn to_text(rows: &[ReportRow]) -> String {
    let mut out = String::new();
    out.push_str("site");
    for kind in LimitKind::ALL {
        out.push('\t');
        out.push_str(kind.as_str());
        out.push_str(" hour/day/week");
    }
    out.push_str(
        "\trequest budget\twrite budget\tcache share\tredirect fill\talias fill\talways\tchange with\n",
    );
    if rows.is_empty() {
        out.push_str("(no site met a limit in the last 7 days)\n");
        return out;
    }
    let limit = |limit: Option<Limit>, unit: &str| match limit {
        None => "-".to_string(),
        Some(limit) => format!(
            "{}{unit}{}",
            limit.value,
            if limit.own { " (own)" } else { "" }
        ),
    };
    for row in rows {
        out.push_str(&row.machine_name.replace(char::is_control, " "));
        for counts in &row.counts {
            out.push_str(&format!(
                "\t{} {}/{}/{}",
                counts.kind, counts.hour, counts.day, counts.week
            ));
        }
        let (redirect_share, alias_share) = shares_of(row.cache_share.value);
        let fill = |fill: Option<CacheFill>, share: u64| match fill {
            Some(fill) => format!("{}/{}", fill.held, fill.share),
            None => format!("-/{share}"),
        };
        out.push_str(&format!(
            "\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            limit(row.requests, ""),
            limit(row.writes, ""),
            limit(Some(row.cache_share), "%"),
            fill(row.redirect_fill, redirect_share),
            fill(row.alias_fill, alias_share),
            if row.always_triggering {
                format!("always triggering ({} of 24 hours)", row.hours_triggered)
            } else {
                "-".to_string()
            },
            row.command,
        ));
    }
    out
}
