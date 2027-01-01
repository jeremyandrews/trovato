//! Configuration loaded from environment variables.

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::plugin::PluginPath;

/// Default cache TTL in seconds (1 minute).
const DEFAULT_CACHE_TTL: u64 = 60;

/// Cache configuration loaded from `CACHE_TTL*` environment variables.
///
/// The content type and gather query settings are reload intervals, not entry
/// lifetimes (B332, B349); they keep their `CACHE_TTL_` names for
/// compatibility. Each per-cache TTL defaults to `CACHE_TTL` if its own variable is unset.
/// `CACHE_TTL` itself defaults to 60 seconds.
#[derive(Debug, Clone)]
pub struct CacheConfig {
    /// How often each server rereads the content types from the database
    /// (`CACHE_TTL_CONTENT_TYPES`), to pick up a type written elsewhere whose
    /// generation bump it missed. Not an expiry: the registry's entries never
    /// expire on a clock (B332).
    pub ttl_content_types: Duration,
    /// Gather query registry reload interval.
    pub ttl_gather_queries: Duration,
    /// Permission cache entry TTL.
    pub ttl_permissions: Duration,
    /// User cache entry TTL.
    pub ttl_users: Duration,
    /// Item cache entry TTL.
    pub ttl_items: Duration,
    /// Category cache entry TTL.
    pub ttl_categories: Duration,
}

impl CacheConfig {
    /// Load cache configuration from environment variables.
    ///
    /// Resolution: each `CACHE_TTL_<NAME>` falls back to `CACHE_TTL`,
    /// which itself defaults to 60 seconds.
    pub fn from_env() -> Self {
        Self::from_lookup(&env_lookup)
    }

    /// Resolve the cache configuration from an arbitrary settings source,
    /// with the same fallbacks as [`Self::from_env`].
    pub(crate) fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let read = |name: &str| lookup(name).and_then(|v| v.parse::<u64>().ok());
        let global = read("CACHE_TTL").unwrap_or(DEFAULT_CACHE_TTL);
        Self {
            ttl_content_types: Duration::from_secs(
                read("CACHE_TTL_CONTENT_TYPES").unwrap_or(global),
            ),
            ttl_gather_queries: Duration::from_secs(
                read("CACHE_TTL_GATHER_QUERIES").unwrap_or(global),
            ),
            ttl_permissions: Duration::from_secs(read("CACHE_TTL_PERMISSIONS").unwrap_or(global)),
            ttl_users: Duration::from_secs(read("CACHE_TTL_USERS").unwrap_or(300)),
            ttl_items: Duration::from_secs(read("CACHE_TTL_ITEMS").unwrap_or(300)),
            ttl_categories: Duration::from_secs(read("CACHE_TTL_CATEGORIES").unwrap_or(300)),
        }
    }
}

/// How a `from_lookup` constructor asks for a setting: by name, `None` when not
/// configured.
///
/// Every group of settings in the kernel resolves through one of these rather
/// than reading the environment directly, which is what lets the resolution be
/// tested from an explicit map. [`env_lookup`] is the one adapter that closes
/// over the real environment, and `Config::from_env` is the only place it is
/// used.
///
/// A trait object rather than a generic, so the parse helpers below can be
/// ordinary functions instead of one monomorphized per call site.
pub(crate) type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The lookup that reads the real process environment.
///
/// Deliberately the only one: `Config::from_env` is the single boundary at which
/// this process's environment is consulted, so nothing downstream of it has to
/// re-read a variable, and no test has to mutate one to steer behaviour.
fn env_lookup(name: &str) -> Option<String> {
    env::var(name).ok()
}

/// Parse a looked-up setting via [`std::str::FromStr`], falling back to
/// `default` when it is absent or unparseable.
pub(crate) fn parse_or<T: std::str::FromStr>(lookup: Lookup<'_>, name: &str, default: T) -> T {
    lookup(name)
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// The upload ceiling from `UPLOAD_MAX_FILE_SIZE`: bytes or a `KiB`, `MiB` or
/// `GiB` suffix, 10 MiB when unset or empty. A value that is not a size, or is
/// above 1 GiB (an upload is held in memory), stops the process starting with
/// a message that says why, rather than quietly running with another number.
pub(crate) fn upload_ceiling_from(lookup: Lookup<'_>) -> Result<u64> {
    use crate::file::limits::{
        DEFAULT_UPLOAD_MAX_FILE_SIZE, MAX_UPLOAD_CEILING, UPLOAD_CEILING_VARIABLE, format_size,
        parse_size,
    };
    let Some(raw) = lookup(UPLOAD_CEILING_VARIABLE).filter(|v| !v.trim().is_empty()) else {
        return Ok(DEFAULT_UPLOAD_MAX_FILE_SIZE);
    };
    let bytes = parse_size(&raw).map_err(|e| anyhow::anyhow!("{UPLOAD_CEILING_VARIABLE}: {e}"))?;
    if bytes > MAX_UPLOAD_CEILING {
        anyhow::bail!(
            "{UPLOAD_CEILING_VARIABLE} is {}, above the {} limit: an upload is held in memory, \
             so a larger ceiling is refused (use a value up to {})",
            format_size(bytes),
            format_size(MAX_UPLOAD_CEILING),
            format_size(MAX_UPLOAD_CEILING),
        );
    }
    Ok(bytes)
}

/// The shortest `HEALTH_TOKEN` accepted: it is checked on requests that no
/// rate limit slows down.
const MIN_HEALTH_TOKEN_LEN: usize = 32;

/// Parse a boolean-ish looked-up setting. Truthy: `1`, `true`, `yes`, `on`
/// (case-insensitive); anything else present is `false`; absent is `default`.
pub(crate) fn parse_bool_or(lookup: Lookup<'_>, name: &str, default: bool) -> bool {
    lookup(name).map_or(default, |v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Parse a looked-up setting that must be positive to be meaningful, falling
/// back to `default` when it is absent, unparseable, or zero.
///
/// Zero is rejected rather than honoured for every setting that uses this: a
/// zero over-fetch factor, scan cap, or round cap would make the loop it bounds
/// either infinite or unable to return a single row.
pub(crate) fn parse_positive_u64_or(lookup: Lookup<'_>, name: &str, default: u64) -> u64 {
    Some(parse_or(lookup, name, default))
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// As [`parse_positive_u64_or`], for a `u32`.
pub(crate) fn parse_positive_or(lookup: Lookup<'_>, name: &str, default: u32) -> u32 {
    lookup(name)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

impl crate::plugin::PluginConfig {
    /// Load the plugin runtime configuration from environment variables.
    ///
    /// Pooling-allocator sizing:
    /// - `PLUGIN_MAX_INSTANCES` (default 1000) — total pooled instances.
    /// - `PLUGIN_MAX_MEMORY_PAGES` (default 1024 = 64 MiB) — per-instance slab.
    ///
    /// Per-`Store` limiter ([`ResourceLimits`](crate::plugin::limits::ResourceLimits),
    /// WASM-4):
    /// - `PLUGIN_LIMIT_MEMORY_BYTES` (default 64 MiB) — linear-memory cap.
    /// - `PLUGIN_LIMIT_TABLE_ELEMENTS` (default 10000) — table element cap.
    /// - `PLUGIN_LIMIT_MEMORIES` (default 1) — memories per `Store`.
    /// - `PLUGIN_LIMIT_TABLES` (default 1) — tables per `Store`.
    /// - `PLUGIN_LIMIT_INSTANCES` (default 1) — instances per `Store`.
    /// - `PLUGIN_ENABLE_FUEL` (default true): fuel metering.
    /// - `PLUGIN_FUEL_LIMIT` (default 10_000_000_000) — per-`Store` fuel budget.
    ///   Zero reads as the default.
    /// - `PLUGIN_BACKGROUND_FUEL_LIMIT`: the budget of a background tap. The
    ///   default is 1_000_000_000 for each second of its deadline (so
    ///   150_000_000_000), and never less than `PLUGIN_FUEL_LIMIT`.
    /// - `PLUGIN_BACKGROUND_TAP_DEADLINE_SECS` (default 150) — epoch budget for
    ///   a background tap, and so the longest a single queue job may burn CPU.
    ///
    /// A plugin's SQL (B365); zero is not a limit, so it reads as the default:
    /// - `PLUGIN_LIMIT_QUERY_ROWS` (default 10000): rows one statement returns.
    /// - `PLUGIN_LIMIT_QUERY_BYTES` (default 16 MiB): bytes one statement returns.
    /// - `PLUGIN_LOCK_TIMEOUT_MS` (default 2000): the wait for a lock.
    /// - `PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS` (default 1800): one statement
    ///   of a plugin's migration.
    ///
    /// Every variable falls back to its documented default when unset or
    /// unparseable. The pool slab and the limiter memory cap are kept coherent at
    /// engine creation (the slab is raised to never fall below the limiter cap).
    ///
    /// This is a one-line edge over `from_lookup`, which holds all of the
    /// resolution logic and the variable names. The split is what lets the
    /// resolution be tested without mutating the process environment.
    pub fn from_env() -> Self {
        Self::from_lookup(env_lookup)
    }

    /// Resolve the plugin runtime configuration from an arbitrary settings
    /// lookup, as documented on [`Self::from_env`].
    ///
    /// The lookup, not the process environment, is the only source of values, so
    /// a test can drive every documented variable — and every documented default
    /// — from an explicit map with nothing global involved.
    pub(crate) fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        use crate::plugin::limits::ResourceLimits;
        let cfg_defaults = Self::default();
        let lim_defaults = ResourceLimits::default();
        let lookup: Lookup<'_> = &lookup;
        let fuel_limit =
            parse_positive_u64_or(lookup, "PLUGIN_FUEL_LIMIT", lim_defaults.fuel_limit);
        // A site that gave its background taps more time, or every call more
        // fuel, gets the fuel that goes with it.
        let background_fuel = parse_or(
            lookup,
            "PLUGIN_BACKGROUND_TAP_DEADLINE_SECS",
            lim_defaults.background_tap_epoch_deadline_secs,
        )
        .saturating_mul(1_000_000_000)
        .max(fuel_limit);
        Self {
            max_instances: parse_or(lookup, "PLUGIN_MAX_INSTANCES", cfg_defaults.max_instances),
            max_memory_pages: parse_or(
                lookup,
                "PLUGIN_MAX_MEMORY_PAGES",
                cfg_defaults.max_memory_pages,
            ),
            limits: ResourceLimits {
                max_memory_bytes: parse_or(
                    lookup,
                    "PLUGIN_LIMIT_MEMORY_BYTES",
                    lim_defaults.max_memory_bytes,
                ),
                max_table_elements: parse_or(
                    lookup,
                    "PLUGIN_LIMIT_TABLE_ELEMENTS",
                    lim_defaults.max_table_elements,
                ),
                max_memories: parse_or(lookup, "PLUGIN_LIMIT_MEMORIES", lim_defaults.max_memories),
                max_tables: parse_or(lookup, "PLUGIN_LIMIT_TABLES", lim_defaults.max_tables),
                max_instances: parse_or(
                    lookup,
                    "PLUGIN_LIMIT_INSTANCES",
                    lim_defaults.max_instances,
                ),
                enable_fuel: parse_bool_or(lookup, "PLUGIN_ENABLE_FUEL", lim_defaults.enable_fuel),
                fuel_limit,
                background_fuel_limit: parse_positive_u64_or(
                    lookup,
                    "PLUGIN_BACKGROUND_FUEL_LIMIT",
                    background_fuel,
                ),
                query_max_rows: parse_positive_u64_or(
                    lookup,
                    "PLUGIN_LIMIT_QUERY_ROWS",
                    lim_defaults.query_max_rows,
                ),
                query_max_bytes: parse_positive_u64_or(
                    lookup,
                    "PLUGIN_LIMIT_QUERY_BYTES",
                    lim_defaults.query_max_bytes,
                ),
                query_lock_timeout_ms: parse_positive_u64_or(
                    lookup,
                    "PLUGIN_LOCK_TIMEOUT_MS",
                    lim_defaults.query_lock_timeout_ms,
                ),
                migration_statement_timeout_secs: parse_positive_u64_or(
                    lookup,
                    "PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS",
                    lim_defaults.migration_statement_timeout_secs,
                ),
                background_tap_epoch_deadline_secs: parse_or(
                    lookup,
                    "PLUGIN_BACKGROUND_TAP_DEADLINE_SECS",
                    lim_defaults.background_tap_epoch_deadline_secs,
                ),
                request_wallclock_ceiling_secs: parse_or(
                    lookup,
                    "PLUGIN_REQUEST_WALLCLOCK_SECS",
                    lim_defaults.request_wallclock_ceiling_secs,
                ),
                background_wallclock_ceiling_secs: parse_or(
                    lookup,
                    "PLUGIN_BACKGROUND_WALLCLOCK_SECS",
                    lim_defaults.background_wallclock_ceiling_secs,
                ),
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::plugin::PluginConfig;
    use std::collections::HashMap;

    /// Drive [`PluginConfig::from_lookup`] from an explicit settings map.
    ///
    /// Nothing here touches the process environment: the variable *names* still
    /// live in `from_lookup`, so a name typo fails these tests, while the
    /// resolution runs against values this test owns outright.
    fn from_map(pairs: &[(&str, &str)]) -> PluginConfig {
        let settings: HashMap<&str, &str> = pairs.iter().copied().collect();
        PluginConfig::from_lookup(|name| settings.get(name).map(|v| (*v).to_string()))
    }

    /// Every documented variable steers its field, under its documented name.
    #[test]
    fn plugin_config_lookup_overrides_every_documented_setting() {
        let config = from_map(&[
            ("PLUGIN_MAX_INSTANCES", "42"),
            ("PLUGIN_MAX_MEMORY_PAGES", "128"),
            ("PLUGIN_LIMIT_MEMORY_BYTES", "1048576"),
            ("PLUGIN_LIMIT_TABLE_ELEMENTS", "7"),
            ("PLUGIN_LIMIT_MEMORIES", "4"),
            ("PLUGIN_LIMIT_TABLES", "5"),
            ("PLUGIN_LIMIT_INSTANCES", "3"),
            ("PLUGIN_ENABLE_FUEL", "true"),
            ("PLUGIN_FUEL_LIMIT", "555"),
            ("PLUGIN_BACKGROUND_FUEL_LIMIT", "556"),
            ("PLUGIN_LIMIT_QUERY_ROWS", "8"),
            ("PLUGIN_LIMIT_QUERY_BYTES", "9"),
            ("PLUGIN_LOCK_TIMEOUT_MS", "10"),
            ("PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS", "11"),
        ]);
        assert_eq!(config.max_instances, 42);
        assert_eq!(config.max_memory_pages, 128);
        assert_eq!(config.limits.max_memory_bytes, 1_048_576);
        assert_eq!(config.limits.max_table_elements, 7);
        assert_eq!(config.limits.max_memories, 4);
        assert_eq!(config.limits.max_tables, 5);
        assert_eq!(config.limits.max_instances, 3);
        assert!(config.limits.enable_fuel);
        assert_eq!(config.limits.fuel_limit, 555);
        assert_eq!(config.limits.background_fuel_limit, 556);
        assert_eq!(config.limits.query_max_rows, 8);
        assert_eq!(config.limits.query_max_bytes, 9);
        assert_eq!(config.limits.query_lock_timeout_ms, 10);
        assert_eq!(config.limits.migration_statement_timeout_secs, 11);
    }

    /// Nothing configured yields the documented defaults.
    ///
    /// "Nothing configured" is asserted, not hoped for: the old shape of this
    /// test read the real environment, so a CI runner or developer shell that
    /// exported any `PLUGIN_*` variable failed it spuriously.
    #[test]
    fn plugin_config_defaults_when_nothing_is_configured() {
        let config = from_map(&[]);
        assert_eq!(config.max_instances, 1000);
        assert_eq!(config.max_memory_pages, 1024);
        assert_eq!(config.limits.max_memory_bytes, 64 * 1024 * 1024);
        assert_eq!(config.limits.max_table_elements, 10_000);
        assert_eq!(config.limits.max_memories, 1);
        assert_eq!(config.limits.max_tables, 1);
        assert_eq!(config.limits.max_instances, 1);
        assert!(config.limits.enable_fuel);
        assert_eq!(config.limits.fuel_limit, 10_000_000_000);
        assert_eq!(config.limits.background_fuel_limit, 150_000_000_000);
        assert_eq!(config.limits.query_max_rows, 10_000);
        assert_eq!(config.limits.query_max_bytes, 16 * 1024 * 1024);
        assert_eq!(config.limits.query_lock_timeout_ms, 2_000);
        assert_eq!(config.limits.migration_statement_timeout_secs, 1_800);
    }

    /// Background taps that were given more time, or a site that gave every
    /// call more fuel, need no second setting.
    #[test]
    fn background_fuel_follows_the_deadline_and_the_fuel_of_a_call() {
        let fuel = |vars: &[(&str, &str)]| from_map(vars).limits.background_fuel_limit;
        let time = ("PLUGIN_BACKGROUND_TAP_DEADLINE_SECS", "1800");
        assert_eq!(fuel(&[time]), 1_800_000_000_000);
        assert_eq!(
            fuel(&[("PLUGIN_FUEL_LIMIT", "500000000000")]),
            500_000_000_000
        );
        assert_eq!(fuel(&[time, ("PLUGIN_BACKGROUND_FUEL_LIMIT", "7")]), 7);
    }

    /// PostgreSQL reads a timeout of zero as none, and zero rows would refuse
    /// every answer: neither is a limit anyone meant.
    #[test]
    fn a_plugin_sql_limit_of_zero_is_the_default() {
        let zero = from_map(&[
            ("PLUGIN_LIMIT_QUERY_ROWS", "0"),
            ("PLUGIN_LIMIT_QUERY_BYTES", "0"),
            ("PLUGIN_LOCK_TIMEOUT_MS", "0"),
            ("PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS", "0"),
            ("PLUGIN_FUEL_LIMIT", "0"),
            ("PLUGIN_BACKGROUND_FUEL_LIMIT", "0"),
        ]);
        assert_eq!(zero.limits.fuel_limit, 10_000_000_000);
        assert_eq!(zero.limits.background_fuel_limit, 150_000_000_000);
        assert_eq!(zero.limits.query_max_rows, 10_000);
        assert_eq!(zero.limits.query_max_bytes, 16 * 1024 * 1024);
        assert_eq!(zero.limits.query_lock_timeout_ms, 2_000);
        assert_eq!(zero.limits.migration_statement_timeout_secs, 1_800);
    }

    /// The documented "unset *or unparseable*" fallback, which the old
    /// env-mutating test never covered.
    #[test]
    fn plugin_config_unparseable_values_fall_back_to_defaults() {
        let config = from_map(&[
            ("PLUGIN_MAX_INSTANCES", "many"),
            ("PLUGIN_MAX_MEMORY_PAGES", ""),
            ("PLUGIN_LIMIT_MEMORY_BYTES", "64 MiB"),
            ("PLUGIN_FUEL_LIMIT", "-1"),
        ]);
        assert_eq!(config.max_instances, 1000);
        assert_eq!(config.max_memory_pages, 1024);
        assert_eq!(config.limits.max_memory_bytes, 64 * 1024 * 1024);
        assert_eq!(config.limits.fuel_limit, 10_000_000_000);
    }

    /// Surrounding whitespace is tolerated, and only the documented spellings
    /// are truthy — a present-but-unrecognized value is `false`, not the
    /// default, which is what `parse_bool_or` promises.
    #[test]
    fn plugin_config_boolean_spellings() {
        for truthy in ["1", "true", "TRUE", "yes", "on", " on "] {
            assert!(
                from_map(&[("PLUGIN_ENABLE_FUEL", truthy)])
                    .limits
                    .enable_fuel,
                "{truthy:?} should enable fuel"
            );
        }
        for falsy in ["0", "false", "off", "no", "maybe", ""] {
            assert!(
                !from_map(&[("PLUGIN_ENABLE_FUEL", falsy)])
                    .limits
                    .enable_fuel,
                "{falsy:?} should not enable fuel"
            );
        }
        assert_eq!(
            from_map(&[("PLUGIN_MAX_INSTANCES", " 42 ")]).max_instances,
            42
        );
    }
}

/// The configuration that request handling reads.
///
/// Everything here used to be read from the process environment at the point of
/// use — per request for the CSP headers, the cron key and the tenant strategy,
/// per query for the slow-request threshold, per served file for the static
/// search path. Reading the environment lazily and repeatedly meant the only way
/// to steer any of it was to mutate a process-global, which is what forced the
/// test suite into `set_var`. Resolved once by [`Config::from_env`] and carried
/// on `AppState`, these are ordinary inputs a caller can set.
///
/// Kept separate from [`Config`] rather than putting `Config` itself on
/// `AppState`: `Config` holds `database_url`, `smtp_password` and `jwt_secret`,
/// and `AppState` is handed to every request handler in the process.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Maximum size of one downloadable archive volume.
    pub data_export_part_max_bytes: usize,
    /// Hours a completed archive remains available.
    pub data_export_retention_hours: u32,
    /// Static-asset search path. A later directory wins a collision.
    pub static_dirs: Vec<PathBuf>,

    /// Where the Pagefind index is written and served from (`PAGEFIND_OUTPUT_DIR`,
    /// default `pagefind` under the first static directory). Its URL is
    /// `/static/pagefind/` wherever it lives. On several servers it is a
    /// directory they share, so the index one server builds is the one every
    /// server serves.
    pub pagefind_output_dir: PathBuf,

    /// Secret path segment guarding `POST /cron/{key}` (`CRON_KEY`). `None`
    /// when unset, empty or the retired example value `default-cron-key`: HTTP
    /// cron is then disabled and the route refuses every key.
    pub cron_key: Option<String>,

    /// Security response headers, with the Content-Security-Policy already
    /// assembled. Built once so serving a response is a header clone rather
    /// than two environment reads and a string concatenation.
    pub security_headers: crate::middleware::SecurityHeaders,

    /// The tile server maps are drawn on (`MAP_TILE_URL`,
    /// `MAP_TILE_ATTRIBUTION`, `MAP_TILE_ATTRIBUTION_URL`): OpenStreetMap's
    /// own when unset, `None` when `MAP_TILE_URL` is empty and maps are off
    /// for the install. Its origin is the one a map page's `img-src`
    /// gains (`security_headers`).
    pub map_tiles: Option<crate::display::map::MapTiles>,

    /// Tenant resolution strategy for each request.
    pub tenant_resolution: crate::middleware::TenantResolution,

    /// A hostname that always carries the default tenant, exempt from
    /// host-mode resolution: network administration, signup, incoming
    /// webhooks (`NETWORK_HOST`). Only meaningful once
    /// `TENANT_RESOLUTION_METHOD=host`.
    pub network_host: Option<String>,

    /// The base domain host-mode subdomains are created under (`BASE_DOMAIN`,
    /// e.g. `trovato.site`). A custom domain may not equal it or be a
    /// subdomain of it. Only meaningful once `TENANT_RESOLUTION_METHOD=host`.
    pub base_domain: Option<String>,

    /// Bearer token gating `GET /_tenant/domain-allowed`
    /// (`DOMAIN_CHECK_SECRET`), the reverse-proxy on-demand-TLS authorization
    /// endpoint. Unset: only a loopback caller sees it, the same rule
    /// `/metrics` uses (see `crate::routes::health::is_operator`).
    pub domain_check_secret: Option<String>,

    /// Request duration above which a request is logged as slow, and above five
    /// times which it is logged as an error.
    pub slow_request_threshold_ms: u128,

    /// Who sees the per-request counts in `Server-Timing` (`SERVER_TIMING`:
    /// `admin`, the default, `all` or `off`). Everyone else gets `total` only,
    /// which is all any visitor got before.
    pub server_timing: crate::middleware::ServerTimingDetail,

    /// Record each statement's fingerprint in the request profile. No
    /// environment variable sets it: the performance tests do, through
    /// `Config`, and span export reads statements for itself.
    pub profile_fingerprints: bool,

    /// Bearer token that reads `/metrics` from any address (`METRICS_TOKEN`,
    /// at least 32 characters). Unset: only a loopback caller with no
    /// forwarding header does; everyone else gets a 404.
    pub metrics_token: Option<String>,

    /// Write to the database and the file store once a minute and export the
    /// result on `/metrics` (`WRITE_PROBE`, default false).
    pub write_probe: bool,

    /// Retention window for the kernel security audit stream, in days.
    pub security_audit_retention_days: i64,

    /// What of a client address may be stored (`CLIENT_IP_STORAGE`: `full`, the
    /// default, `truncated` or `none`). Applied wherever an address is written to
    /// the database, the session index or a log. See [`crate::client_addr`].
    pub client_ip_storage: crate::client_addr::ClientIpStorage,

    /// Whether the session cookie, the only cookie the kernel sets, carries
    /// `Secure` (`COOKIE_SECURE`: `always`, the default, or `never`). `never`
    /// is refused with an `https://` `SITE_URL` or `COOKIE_SAME_SITE=none`.
    /// See [`crate::session::CookieSecure`].
    pub cookie_secure: crate::session::CookieSecure,

    /// The site log keeps at most this many days (`SYSTEM_LOG_RETENTION_DAYS`,
    /// default 30) ...
    pub system_log_retention_days: i64,
    /// ... and at most this many rows (`SYSTEM_LOG_MAX_ROWS`, default
    /// 100,000), whichever is smaller.
    pub system_log_max_rows: i64,

    /// Days the erasure ledger keeps a deleted account's id
    /// (`ERASURE_LEDGER_RETENTION_DAYS`, default 400). Set it longer than
    /// the oldest backup you keep, or a restore of that backup cannot be
    /// erased again by `trovato user replay-erasures`.
    pub erasure_ledger_retention_days: i64,

    /// Whether the kernel may ask GitHub whether a newer release exists.
    ///
    /// `UPDATE_CHECK=0` (or `false`/`off`/`no`) turns it off for the process, which
    /// is the switch an air-gapped deployment needs: it must not depend on a
    /// database row being right. There is also an `update_check` site setting, and
    /// the check runs only when both allow it.
    pub update_check_enabled: bool,

    /// The latest-release endpoint the check asks.
    ///
    /// Configurable so a test can point it at a local server, which is also how the
    /// integration test drives the real cron path without touching the network.
    pub update_check_endpoint: String,

    /// Minimum seconds between update checks. Default one day.
    pub update_check_interval_secs: u64,

    /// The site's public base URL, the same value email links are built from.
    ///
    /// Request handling needs it for the absolute URLs that only make sense
    /// off-site: `<link rel="canonical">` and the Open Graph tags, which a
    /// crawler or a link unfurler resolves with no request context to resolve a
    /// relative path against.
    pub site_url: String,

    /// `SITE_URL_ALIASES`, normalised: host names (lower case, no port) whose
    /// requests are answered with a `301` to the same path on `SITE_URL`.
    pub site_url_aliases: Vec<String>,

    /// D-26 over-fetch and backfill bounds for access-filtered gather pages.
    pub gather_access: crate::gather::GatherAccessConfig,

    /// How long an AI search query expansion is cached, in seconds.
    ///
    /// `CACHE_TTL_SEARCH_EXPAND`, default 30 days. Long on purpose: an expansion
    /// is a set of related terms for a query, it costs provider tokens to
    /// produce, and it does not go stale the way content does. Zero disables the
    /// cache, which is the switch to reach for when tuning the prompt.
    ///
    /// Lives here rather than in [`CacheConfig`] because request handling reads it
    /// per call; the TTLs there are held by long-lived services instead.
    pub search_expand_cache_ttl: u64,

    /// Process-level override of the built-in cron scheduler's interval
    /// (`CRON_INTERVAL_SECS`), seconds. Unset: the `cron_interval_secs`
    /// `site_config` row decides, edited on the cron report. Set (including to
    /// `0`, which turns the scheduler off): this wins outright, the same
    /// precedence `UPDATE_CHECK` gives the environment over a site setting.
    pub cron_interval_override: Option<u64>,

    /// The most rows of one site a background claim takes while another site
    /// has ready rows (`QUEUE_SITE_CONCURRENCY_CAP`, `host` mode only). Unset:
    /// [`crate::background_fair::DEFAULT_SITE_CAP`].
    pub queue_site_cap: Option<usize>,

    /// Each site's share of the redirect and alias caches, a percentage from
    /// 1 to 100 (`TROVATO_RATE_LIMIT_SITE_CACHE_SHARE`, `host` mode only,
    /// BG66c). Set, it wins over the `rate_limit.site_cache_share` setting;
    /// unset, the setting decides, else
    /// [`crate::cache::site_share::DEFAULT_SHARE_PERCENT`].
    pub site_cache_share: Option<u8>,

    /// Edge caching headers (B303): `EDGE_CACHE_MAX_AGE`,
    /// `EDGE_CACHE_S_MAXAGE` and `EDGE_CACHE_TAG_HEADER`. See
    /// `crate::middleware::edge_cache`.
    pub edge_cache: crate::middleware::EdgeCacheConfig,

    /// The largest upload the process accepts, in bytes (`UPLOAD_MAX_FILE_SIZE`,
    /// bytes or a `KiB`, `MiB` or `GiB` suffix; default 10 MiB, at most 1 GiB).
    /// An administrator can set lower limits on `/admin/config/media`, never
    /// higher ones. An upload is held in memory, so concurrent uploads times
    /// this must fit in it.
    pub upload_max_file_size: u64,
    /// The shared page cache (B313): `PAGE_CACHE_TTL`, off at 0. See
    /// `crate::cache::page`.
    pub page_cache: crate::cache::page::PageCacheConfig,

    /// Process-level overrides of the timer throttles (B278):
    /// `TIMER_MAX_CONCURRENT`, `TIMER_MAX_PER_PLUGIN`, `TIMER_MIN_REPEAT_SECS`
    /// and `TIMER_MAX_PAYLOAD_BYTES`. Each one set wins over the
    /// `timer_settings` `site_config` row edited on `/admin/reports/timers`,
    /// as `CRON_INTERVAL_SECS` wins over the cron interval.
    pub timer_overrides: crate::timer::TimerOverrides,

    /// Whether `/files/` and an image style derivative may serve a stored
    /// path that has no `file_managed` row (`SERVE_UNMANAGED_FILES`, default
    /// `true`, which serves exactly as every site has so far).
    ///
    /// A ported site's files are copied into the store ahead of the importer,
    /// so between the copy and the last `file` record some, or on a flawed
    /// migration all, of them have no row, and with no row there is no
    /// ownership or reference check to refuse a private one with. Set to
    /// `false`, a path with no row is `404` before storage is ever read, so a
    /// migration that failed to register every file can never leak one; set it
    /// back to `true` only once every migrated file has a `file` record.
    pub serve_unmanaged_files: bool,
}

/// The SMTP configuration mail is sent with, as an administrator may see it.
///
/// The environment is the one source of SMTP configuration. This is what the
/// site settings page shows of it: the username and password say only whether
/// they are set, never what they are.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SmtpSummary {
    /// `SMTP_HOST`; `None` means mail is not sent at all.
    pub host: Option<String>,
    /// `SMTP_PORT`.
    pub port: u16,
    /// `SMTP_ENCRYPTION`.
    pub encryption: String,
    /// `SMTP_FROM_EMAIL`.
    pub from: String,
    /// Whether `SMTP_USERNAME` is set.
    pub username_set: bool,
    /// Whether `SMTP_PASSWORD` is set.
    pub password_set: bool,
}

/// Application configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// HTTP server port (default: 3000).
    pub port: u16,

    /// PostgreSQL connection URL.
    pub database_url: String,

    /// Redis connection URL.
    pub redis_url: String,

    /// Maximum database connections in pool (default: 10).
    pub database_max_connections: u32,

    /// Plugin search path (default: a single `./plugins` entry).
    ///
    /// Multiple directories let an application ship its plugins from its own
    /// repository instead of copying build artifacts into the kernel tree,
    /// which is what an external app like Ritrovo needs in order to install
    /// without a Trovato checkout. The first is the bundled directory: a name
    /// that starts with `trovato_` or `test_` loads from it alone, and a name
    /// held by two directories loads from neither, unless
    /// [`Self::plugin_overrides`] lists it.
    pub plugins_dirs: Vec<PathBuf>,

    /// The plugin names an operator lets a directory other than the bundled
    /// one provide, also in place of another copy (`PLUGIN_OVERRIDES`,
    /// default: none). See [`crate::plugin::discovery`].
    pub plugin_overrides: Vec<String>,

    /// Path to uploads directory (default: ./uploads).
    pub uploads_dir: PathBuf,

    /// Base URL for serving uploaded files (default: /files).
    pub files_url: String,

    /// Where uploaded files are stored: `FILE_STORAGE=local` (the default,
    /// `UPLOADS_DIR`) or `FILE_STORAGE=s3` with the `S3_*` settings.
    pub file_storage: crate::file::StorageConfig,

    /// CORS allowed origins (comma-separated, default: "*").
    pub cors_allowed_origins: Vec<String>,

    /// Cookie SameSite policy: "strict", "lax", or "none" (default: "strict").
    pub cookie_same_site: String,

    /// Plugin names to force-disable on first install (from DISABLED_PLUGINS env var).
    pub disabled_plugins: Vec<String>,

    /// The one named plugin, one named private/loopback destination, one named
    /// port each entry grants (`PLUGIN_HTTP_PRIVATE_ALLOW`). Empty (the
    /// default) is today's behaviour: no plugin reaches a private or loopback
    /// address. See [`crate::plugin_http_allow`].
    pub(crate) plugin_http_private_allow: crate::plugin_http_allow::PluginHttpAllow,

    /// Plugins the operator allows to mail an address they supply
    /// (`PLUGIN_MAIL_ADDRESS_ALLOW`), the second half of the double opt in for
    /// `mail.send-to-address`. Empty (the default) grants none. See
    /// [`crate::plugin_mail_allow`].
    pub plugin_mail_address_allow: crate::plugin_mail_allow::PluginMailAddressAllow,

    /// SMTP host for email delivery. When None, email is disabled.
    pub smtp_host: Option<String>,

    /// SMTP port (default: 587).
    pub smtp_port: u16,

    /// SMTP username for authentication.
    pub smtp_username: Option<String>,

    /// SMTP password for authentication.
    pub smtp_password: Option<String>,

    /// SMTP encryption mode: "starttls" (default), "tls", or "none".
    pub smtp_encryption: String,

    /// From address for outgoing email.
    pub smtp_from_email: String,

    /// Which providers fill each slot (`SLOT_MAIL_TRANSPORT`, `SLOT_MAIL_TRANSPORT_BULK`).
    /// Every slot on its built in provider unless the operator says otherwise.
    pub slots: crate::slots::SlotChoices,
    /// The form ids an anonymous visitor must pass the human check on when a
    /// plugin fills `form.human_check` (`HUMAN_CHECK_FORMS`, comma separated;
    /// `services::human_check::DEFAULT_FORMS` when unset).
    pub human_check_forms: Vec<String>,
    /// What the `file.scan` slot does with a scanner error and an oversize
    /// file, and the most bytes a scanner is handed (`FILE_SCAN_ON_ERROR`,
    /// `FILE_SCAN_OVERSIZE`, `FILE_SCAN_MAX_BYTES`; strict by default).
    pub file_scan: crate::services::file_scan::FileScanConfig,

    /// Days a found geocoding answer is cached (`GEOCODE_CACHE_DAYS`, default 30;
    /// at least 1). A `not_found` answer is cached for one day regardless.
    pub geocode_cache_days: u32,

    /// Public site URL for constructing links in emails.
    pub site_url: String,

    /// `SITE_URL_ALIASES`: comma separated host names (no scheme) that used to
    /// be the site's address. A request whose `Host` is one of them gets a `301`
    /// to the same path and query on `SITE_URL`'s origin, except the health
    /// probes, the ACME challenge and the WebAuthn related origins document.
    /// Startup refuses an alias equal to the `SITE_URL` host (a redirect loop).
    /// Empty by default: no redirect.
    pub site_url_aliases: Vec<String>,

    /// `WEBAUTHN_RP_ID`: the WebAuthn relying party id passkeys are bound to.
    ///
    /// Unset means the host of `SITE_URL`, which is what the kernel always
    /// did. Keep the old id after a move to a new domain so the passkeys
    /// registered under it keep working, with `webauthn_related_origins` naming
    /// the new origin. Startup refuses an id that is neither the `SITE_URL`
    /// host nor a registrable parent of it unless related origins are set, and
    /// an IP address.
    pub webauthn_rp_id: Option<String>,

    /// `WEBAUTHN_RELATED_ORIGINS`: comma separated `https://` origins besides
    /// `SITE_URL` a passkey ceremony may run from (WebAuthn related origin
    /// requests). Non empty turns on `GET /.well-known/webauthn`. Empty by
    /// default.
    pub webauthn_related_origins: Vec<String>,

    /// Maximum allowed `per_page` for Gather queries (default: 100).
    ///
    /// Runtime request parameters are clamped to this value. Gather
    /// definition `items_per_page` is not clamped — only the runtime
    /// request parameter is.
    pub gather_max_page_size: u32,

    /// Language negotiation methods, in priority order.
    ///
    /// Comma-separated list from `LANGUAGE_NEGOTIATION_METHODS` env var.
    /// Supported methods: `url_prefix`, `accept_header`, `cookie`.
    /// Default: `url_prefix,accept_header`.
    /// Single-language sites skip negotiation entirely regardless of this setting.
    pub language_negotiation_methods: Vec<String>,

    /// Template search path (default: a single `./templates` entry).
    ///
    /// Read once here rather than by the theme engine, so a caller that wants a
    /// different template root sets a field instead of an environment variable.
    /// Later directories override earlier ones.
    pub templates_dirs: Vec<PathBuf>,

    /// Where the deployment's themes are found (`THEMES_DIR`, default a single
    /// `./themes` entry): each a directory holding `theme.toml`. A search path
    /// like `TEMPLATES_DIR`; a later entry's theme replaces an earlier one of
    /// the same name. See `theme::registry`.
    pub themes_dirs: Vec<PathBuf>,

    /// Proxies whose `X-Forwarded-For` and `X-Forwarded-Proto` headers are
    /// believed (`TRUSTED_PROXIES`: comma-separated addresses and CIDR ranges).
    /// `X-Forwarded-Proto` from one of them is the only way a response gets
    /// `Strict-Transport-Security`.
    ///
    /// Empty means trust none, which is the safe default: an unset
    /// `TRUSTED_PROXIES` must not let any client spoof its own address. An entry
    /// that does not parse fails startup. See [`crate::client_addr`].
    pub trusted_proxies: crate::client_addr::TrustedProxies,

    /// HMAC secret for OAuth2 access tokens. `None` disables OAuth2.
    ///
    /// Kept out of [`RuntimeConfig`] deliberately — it is consumed once at
    /// startup by `OAuthService`, so it never needs to reach a request handler.
    pub jwt_secret: Option<String>,

    /// The master key for [`crate::secret_box::SecretBox`] (B350):
    /// 32 bytes, from `ENCRYPTION_KEY` as 64 hex characters or base64. `None`
    /// disables every feature that encrypts a secret at rest (TOTP enrolment
    /// is the first). A value that is present but not 32 bytes either way is
    /// a startup error, never a silently disabled feature: an operator who
    /// set it meant to enable encryption at rest, and a typo must not look
    /// like success.
    pub encryption_key: Option<EncryptionKey>,

    /// How long graceful shutdown waits for in-flight work (default: 30s).
    pub shutdown_timeout: Duration,

    /// Whether `serve` and the other subcommands apply pending migrations when
    /// they start (`MIGRATE_ON_START`, default true). Off, they never change the
    /// schema: `trovato migrate` does, as its own step, and `serve` waits, not
    /// ready, until the schema it needs is there.
    pub migrate_on_start: bool,

    /// How long the server keeps serving, reporting not ready, after SIGTERM
    /// and before it stops accepting (`SHUTDOWN_DRAIN_SECS`). Defaults to 5
    /// seconds under Kubernetes (`KUBERNETES_SERVICE_HOST` set) and 0 elsewhere,
    /// so a single server stops exactly as fast as it always has.
    pub shutdown_drain: Duration,

    /// Bearer token that sees the health details (pool statistics, services)
    /// from any address (`HEALTH_TOKEN`). Unset: only a loopback caller does.
    pub health_token: Option<String>,

    /// Mail outbox, worker and limit settings (BG18). See [`MailConfig`].
    pub mail: MailConfig,

    /// Text message limits and sender (B318). See [`MessageConfig`].
    pub message: MessageConfig,
    /// The operator's AI setting (`TROVATO_AI`: `on`, the default, `off`, or
    /// `off:<features>`), fixed for the life of the process. The AI services
    /// are built from it; a test steers one app's setting here rather than
    /// through the environment, which every app in the process reads.
    pub ai_operator: String,

    /// The configuration request handling reads. See [`RuntimeConfig`].
    pub runtime: RuntimeConfig,

    /// The `CACHE_TTL*` settings the long-lived services read once, at
    /// construction. Carried here so a caller (a test) can steer one app's
    /// caches without setting a process-wide environment variable.
    pub cache: CacheConfig,
}

/// Mail outbox, worker and limit settings (BG18, `docs/design/mail-queue.md`).
///
/// Every limit is a count; 0 means no limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailConfig {
    /// Worker tasks per process (`MAIL_WORKERS`, default 2, at least 1). The
    /// first only sends transactional mail.
    pub workers: usize,
    /// Attempts before a message is marked failed (`MAIL_MAX_ATTEMPTS`, 12).
    pub max_attempts: i32,
    /// Seconds a claim holds a message before another worker may take it
    /// (`MAIL_CLAIM_LEASE_SECS`, 300, at least 60: a worker stops starting sends
    /// at half the lease).
    pub claim_lease_secs: i64,
    /// Seconds between polls when nothing wakes the worker (`MAIL_POLL_SECS`, 2).
    pub poll_secs: u64,
    /// Messages one claim takes on the general lane (`MAIL_BATCH`, 10).
    pub batch: i64,
    /// Days a finished message keeps its body (`MAIL_BODY_RETENTION_DAYS`, 7).
    pub body_retention_days: i64,
    /// Days a finished message is kept at all (`MAIL_LOG_RETENTION_DAYS`, 90).
    pub log_retention_days: i64,
    /// Bulk messages per site per hour (`MAIL_SITE_HOURLY_LIMIT`, 1000).
    pub site_hourly_limit: i64,
    /// Bulk messages per site per 24 hours (`MAIL_SITE_DAILY_LIMIT`, 5000).
    pub site_daily_limit: i64,
    /// Transactional messages per site per hour
    /// (`MAIL_SITE_TRANSACTIONAL_HOURLY_LIMIT`, 500).
    pub site_transactional_hourly_limit: i64,
    /// Bulk messages for the whole network per hour
    /// (`MAIL_NETWORK_HOURLY_LIMIT`, 20000).
    pub network_hourly_limit: i64,
    /// The mail provider's webhook signing key (`MAIL_WEBHOOK_SIGNING_KEY`).
    /// Unset, the bounce webhook answers 404.
    pub webhook_signing_key: Option<WebhookKey>,
}

/// Text message limits and sender (B318, `docs/design/slots.md`).
///
/// A limit of 0 means no limit. Both limits are checked when a message is
/// queued: a looping plugin costs real money for every message it sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageConfig {
    /// Messages one site may queue per 24 hours (`MESSAGE_DAILY_LIMIT`, 200).
    pub daily_limit: i64,
    /// Messages to one recipient per hour (`MESSAGE_RECIPIENT_HOURLY_LIMIT`, 5).
    pub recipient_hourly_limit: i64,
    /// Attempts before a message is marked failed (`MESSAGE_MAX_ATTEMPTS`, 12).
    pub max_attempts: i32,
    /// The sender id handed to the provider (`MESSAGE_SENDER`): a number or an
    /// alphanumeric id the vendor has approved. Unset, the provider uses its own
    /// configured sender.
    pub sender: Option<String>,
}

impl Default for MessageConfig {
    fn default() -> Self {
        Self::from_lookup(&|_| None)
    }
}

impl MessageConfig {
    /// Resolve from `lookup`, with the documented defaults.
    pub(crate) fn from_lookup(lookup: Lookup<'_>) -> Self {
        // A negative cap is a typo, not an opt-out (zero is the documented one):
        // it falls back to the default rather than disabling the cap.
        let count = |name: &str, default: i64| {
            let v = parse_or(lookup, name, default);
            if v < 0 { default } else { v }
        };
        Self {
            daily_limit: count("MESSAGE_DAILY_LIMIT", 200),
            recipient_hourly_limit: count("MESSAGE_RECIPIENT_HOURLY_LIMIT", 5),
            max_attempts: i32::try_from(parse_positive_or(lookup, "MESSAGE_MAX_ATTEMPTS", 12))
                .unwrap_or(12),
            sender: lookup("MESSAGE_SENDER")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control)),
        }
    }
}

/// A webhook signing key: a secret, so its `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookKey(pub String);

impl std::fmt::Debug for WebhookKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WebhookKey(..)")
    }
}

impl Default for MailConfig {
    fn default() -> Self {
        Self::from_lookup(&|_| None)
    }
}

impl MailConfig {
    /// Resolve from `lookup`, with the documented defaults.
    pub(crate) fn from_lookup(lookup: Lookup<'_>) -> Self {
        let count = |name: &str, default: i64| parse_or(lookup, name, default).max(0);
        Self {
            workers: parse_positive_or(lookup, "MAIL_WORKERS", 2) as usize,
            max_attempts: parse_positive_or(lookup, "MAIL_MAX_ATTEMPTS", 12) as i32,
            claim_lease_secs: i64::from(
                parse_positive_or(lookup, "MAIL_CLAIM_LEASE_SECS", 300).max(60),
            ),
            poll_secs: u64::from(parse_positive_or(lookup, "MAIL_POLL_SECS", 2)),
            batch: i64::from(parse_positive_or(lookup, "MAIL_BATCH", 10)),
            body_retention_days: count("MAIL_BODY_RETENTION_DAYS", 7),
            log_retention_days: count("MAIL_LOG_RETENTION_DAYS", 90).max(1),
            site_hourly_limit: count("MAIL_SITE_HOURLY_LIMIT", 1000),
            site_daily_limit: count("MAIL_SITE_DAILY_LIMIT", 5000),
            site_transactional_hourly_limit: count("MAIL_SITE_TRANSACTIONAL_HOURLY_LIMIT", 500),
            network_hourly_limit: count("MAIL_NETWORK_HOURLY_LIMIT", 20000),
            webhook_signing_key: lookup("MAIL_WEBHOOK_SIGNING_KEY")
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .map(WebhookKey),
        }
    }
}

/// The settings a [`Config`] is resolved from.
///
/// Two lookups rather than one because search-path settings are paths: reading
/// them as `OsString` keeps a directory name that is not valid UTF-8 working,
/// which `env::var` would have rejected outright.
pub(crate) struct Settings<'a> {
    /// Look a setting up as a string.
    pub get: Lookup<'a>,
    /// Look a setting up as an OS string. Used for path-valued settings.
    pub get_os: &'a dyn Fn(&str) -> Option<std::ffi::OsString>,
}

impl Settings<'_> {
    /// Resolve a path-valued setting as a platform search path.
    ///
    /// Splits on the platform path separator (`:` on unix, `;` on windows) via
    /// `env::split_paths`, so a plain single-directory value parses to a
    /// one-element list and every pre-existing deployment keeps its old
    /// behaviour. Empty segments are dropped, which is what makes a trailing or
    /// doubled separator harmless rather than a silent "current directory"
    /// entry. Falls back to `default` when unset, or set to something with no
    /// usable segment at all.
    fn search_path(&self, name: &str, default: &str) -> Vec<PathBuf> {
        split_search_path_value((self.get_os)(name).as_deref(), default)
    }

    /// Where plugins are looked for: `PLUGINS_DIR` and `PLUGIN_OVERRIDES`.
    fn plugin_path(&self) -> PluginPath {
        PluginPath::new(
            self.search_path("PLUGINS_DIR", "./plugins"),
            self.csv("PLUGIN_OVERRIDES", &[]),
        )
    }

    /// Resolve a comma-separated list, dropping empty entries.
    fn csv(&self, name: &str, default: &[&str]) -> Vec<String> {
        (self.get)(name)
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_else(|| default.iter().map(|s| (*s).to_string()).collect())
    }
}

/// The example value `.env.example` used to ship for `CRON_KEY`. Anyone could
/// read it, so a site that still has it has no key.
const RETIRED_CRON_KEY: &str = "default-cron-key";

/// Resolve `CRON_KEY`: `None` (HTTP cron disabled) when it is unset, empty or
/// the retired example value, the key otherwise.
pub(crate) fn resolve_cron_key(raw: Option<String>) -> Option<String> {
    raw.filter(|key| !key.is_empty() && key != RETIRED_CRON_KEY)
}

/// Parse `SITE_URL_ALIASES`: comma separated host names, lower cased, port and
/// trailing dot stripped. A scheme, a path or an alias equal to the `SITE_URL`
/// host is a hard error naming the variable: the last would redirect forever.
pub(crate) fn parse_site_url_aliases(raw: &str, site_url: &str) -> Result<Vec<String>> {
    let site_host = url::Url::parse(site_url)
        .ok()
        .and_then(|u| u.host_str().and_then(crate::models::tenant::normalize_host));
    let mut out: Vec<String> = Vec::new();
    for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        if entry.contains("://") || entry.contains('/') {
            anyhow::bail!(
                "SITE_URL_ALIASES: '{entry}' must be a bare host name, with no scheme or path"
            );
        }
        let host = crate::models::tenant::normalize_host(entry)
            .ok_or_else(|| anyhow::anyhow!("SITE_URL_ALIASES: '{entry}' is not a host name"))?;
        if site_host.as_deref() == Some(host.as_str()) {
            anyhow::bail!(
                "SITE_URL_ALIASES: '{entry}' is the host of SITE_URL; redirecting it would loop"
            );
        }
        if !out.contains(&host) {
            out.push(host);
        }
    }
    Ok(out)
}

/// Resolve `COOKIE_SECURE`, refusing a combination that cannot be right.
///
/// `never` with an `https://` `SITE_URL` is refused: that site is served over
/// HTTPS, so dropping `Secure` only lets the session cookie leak over any plain
/// HTTP request to the same host. `never` with `COOKIE_SAME_SITE=none` is
/// refused because browsers reject a `SameSite=None` cookie without `Secure`,
/// so nobody could log in.
pub(crate) fn cookie_secure_from(
    raw: Option<&str>,
    site_url: &str,
    cookie_same_site: &str,
) -> Result<crate::session::CookieSecure> {
    let cookie_secure = crate::session::CookieSecure::parse(raw.unwrap_or_default())
        .map_err(|e| anyhow::anyhow!("COOKIE_SECURE: {e}"))?;
    if cookie_secure == crate::session::CookieSecure::Never {
        if site_url
            .trim()
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        {
            anyhow::bail!(
                "COOKIE_SECURE=never is refused because SITE_URL ({site_url}) is https://: \
                 a site served over HTTPS must keep its session cookie Secure. \
                 Unset COOKIE_SECURE, or set it to always."
            );
        }
        if cookie_same_site == "none" {
            anyhow::bail!(
                "COOKIE_SECURE=never is refused with COOKIE_SAME_SITE=none: browsers reject \
                 a SameSite=None cookie that is not Secure, so nobody could log in."
            );
        }
    }
    Ok(cookie_secure)
}

/// Where this process's environment says plugins are looked for, for a command
/// that needs nothing else of the configuration.
pub fn plugin_path_from_env() -> PluginPath {
    Settings {
        get: &env_lookup,
        get_os: &env_os_lookup,
    }
    .plugin_path()
}

/// The environment lookup for path-valued settings. See [`env_lookup`].
fn env_os_lookup(name: &str) -> Option<std::ffi::OsString> {
    env::var_os(name)
}

/// Parse an already-read search-path value, as documented on
/// [`Settings::search_path`]. `None` is "the setting is not configured".
pub(crate) fn split_search_path_value(
    value: Option<&std::ffi::OsStr>,
    default: &str,
) -> Vec<PathBuf> {
    let dirs: Vec<PathBuf> = match value {
        Some(value) => env::split_paths(value)
            .filter(|p| !p.as_os_str().is_empty())
            .collect(),
        None => Vec::new(),
    };

    if dirs.is_empty() {
        vec![PathBuf::from(default)]
    } else {
        dirs
    }
}

/// A directory the server writes, as [`check_written_dirs`] looks at it.
struct WrittenDir {
    /// The directory.
    path: PathBuf,
    /// The setting that names it, for messages.
    setting: &'static str,
    /// Whether everything in it has to be the server's too, or it alone.
    recursive: bool,
    /// Whether the server must not start when it belongs to another user.
    required: bool,
}

/// The directories this configuration has the server write.
fn written_dirs(config: &Config) -> Vec<WrittenDir> {
    let mut dirs = Vec::new();
    if matches!(config.file_storage, crate::file::StorageConfig::Local) {
        dirs.push(WrittenDir {
            path: config.uploads_dir.clone(),
            setting: "UPLOADS_DIR",
            recursive: true,
            required: true,
        });
    }
    let pagefind = &config.runtime.pagefind_output_dir;
    // An index somebody published here is one this server would leave stale for
    // ever. Without one, search is the only thing missing. One that may not even
    // be looked at counts as published.
    let published = pagefind
        .join(trovato_search_index::bundle::ENTRY_FILE)
        .try_exists()
        .unwrap_or_else(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    dirs.push(WrittenDir {
        path: pagefind.clone(),
        setting: "PAGEFIND_OUTPUT_DIR",
        recursive: true,
        required: published,
    });
    // The index is built in a directory beside the output directory, so a
    // published one is as stale without this as without its own.
    dirs.push(WrittenDir {
        path: pagefind
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), PathBuf::from),
        setting: "PAGEFIND_OUTPUT_DIR (the build directory beside it)",
        recursive: false,
        required: published,
    });
    dirs
}

/// Look at each directory the server will write, when it starts.
///
/// One it cannot create or write to is a WARN naming the setting to change:
/// search and uploads report the same problem when they run.
///
/// # Errors
///
/// When the uploads, a published search index or the directory it is built in
/// belong to another user, as they do on a volume an image that ran as root
/// wrote. The message names each such directory and the `chown` to run.
pub fn check_written_dirs(config: &Config) -> Result<()> {
    check_dirs(&written_dirs(config), process_owner(), &dir_is_writable)
}

/// [`check_written_dirs`] for the user and group `me`, with `probe` to say
/// whether a directory can be written.
fn check_dirs(
    dirs: &[WrittenDir],
    me: (u32, u32),
    probe: &dyn Fn(&std::path::Path) -> std::io::Result<()>,
) -> Result<()> {
    let mut foreign = Vec::new();
    let mut refused = false;
    for dir in dirs {
        let Err(e) = probe(&dir.path) else {
            continue;
        };
        tracing::warn!(
            path = %dir.path.display(),
            error = %e,
            "{} is not writable; set it, or DATA_DIR, to a writable directory",
            dir.setting
        );
        if let Some(found) = foreign_dir(dir, &e, me.0) {
            refused |= dir.required;
            foreign.push(found);
        }
    }
    if refused {
        anyhow::bail!(foreign_dirs_message(&foreign, me.0, me.1));
    }
    Ok(())
}

/// A directory the server may not write because another user owns it, or owns
/// the one it would be made in.
#[derive(Debug)]
struct ForeignDir {
    path: PathBuf,
    setting: &'static str,
    recursive: bool,
    /// Whether `path` is there: what is owned is its nearest parent otherwise.
    exists: bool,
    /// Whether it may hold other programs' files (`/var/lib`), so that no
    /// command here gives it away.
    shared: bool,
    /// The user and group of what is there.
    owner: (u32, u32),
}

/// `dir` as a [`ForeignDir`], when `error` came back because it is not the user
/// `me`'s. Not for a read only file system or a broken mount, which no `chown`
/// mends.
#[cfg(unix)]
fn foreign_dir(dir: &WrittenDir, error: &std::io::Error, me: u32) -> Option<ForeignDir> {
    use std::os::unix::fs::MetadataExt;
    if error.kind() != std::io::ErrorKind::PermissionDenied {
        return None;
    }
    let path = std::path::absolute(&dir.path).ok()?;
    // The whole file system is never the server's to be given.
    let root = path.parent().is_none();
    if root && dir.recursive {
        return None;
    }
    let (found, meta) = path
        .ancestors()
        .find_map(|p| std::fs::metadata(p).ok().map(|meta| (p, meta)))?;
    let exists = found == path;
    (meta.uid() != me).then(|| ForeignDir {
        exists,
        // Beside a search index elsewhere than at a volume's own top can stand
        // other programs' files.
        shared: !dir.recursive && exists && (root || !is_mount_point(&path)),
        setting: dir.setting,
        recursive: dir.recursive,
        owner: (meta.uid(), meta.gid()),
        path: path.clone(),
    })
}

#[cfg(not(unix))]
fn foreign_dir(_dir: &WrittenDir, _error: &std::io::Error, _me: u32) -> Option<ForeignDir> {
    None
}

/// Whether something is mounted on `path`. Linux lists its mounts; elsewhere a
/// mount is told by its device, which misses a bind mount of the same one.
#[cfg(unix)]
fn is_mount_point(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(real) = path.canonicalize() else {
        return false;
    };
    if let Ok(mounts) = std::fs::read("/proc/self/mountinfo") {
        return lists_mount_point(&mounts, &real);
    }
    let device = |p: &std::path::Path| std::fs::metadata(p).ok().map(|meta| meta.dev());
    real.parent()
        .is_none_or(|above| device(above) != device(&real))
}

/// Whether `mountinfo`, as Linux writes `/proc/self/mountinfo`, has a mount on
/// `path`. The fifth field is the path, with `\040` for a space and the like.
#[cfg(unix)]
fn lists_mount_point(mountinfo: &[u8], path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut escaped = Vec::new();
    for &byte in path.as_os_str().as_bytes() {
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\\') {
            escaped.extend_from_slice(format!("\\{byte:03o}").as_bytes());
        } else {
            escaped.push(byte);
        }
    }
    mountinfo
        .split(|&b| b == b'\n')
        .any(|line| line.split(|&b| b == b' ').nth(4) == Some(escaped.as_slice()))
}

/// The user and group this process runs as.
#[cfg(unix)]
fn process_owner() -> (u32, u32) {
    // SAFETY: both calls take nothing, cannot fail and touch no memory.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

#[cfg(not(unix))]
fn process_owner() -> (u32, u32) {
    (0, 0)
}

/// What the operator is told: whose each directory is, and the one command
/// that hands them all to the user and group the server runs as.
fn foreign_dirs_message(dirs: &[ForeignDir], uid: u32, gid: u32) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    // Quoted for a shell only when it has to be.
    let quoted = |path: &std::path::Path| {
        let text = path.display().to_string();
        let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
        if text.chars().all(plain) {
            text
        } else {
            quote(&text)
        }
    };
    let join = |keep: &dyn Fn(&&ForeignDir) -> bool| -> String {
        dirs.iter()
            .filter(keep)
            .map(|d| format!(" {}", quoted(&d.path)))
            .collect()
    };
    let mut listed = String::new();
    for d in dirs {
        let (owner, group) = d.owner;
        let whose = if d.exists {
            "belongs to"
        } else {
            "does not exist, in a directory of"
        };
        listed.push_str(&format!(
            "\n  {} ({}) {whose} user {owner}, group {group}",
            d.path.display(),
            d.setting
        ));
    }
    let mut commands = Vec::new();
    let missing = join(&|d| !d.exists);
    if !missing.is_empty() {
        commands.push(format!("mkdir -p{missing}"));
    }
    let whole = join(&|d| d.recursive);
    if !whole.is_empty() {
        commands.push(format!("chown -R {uid}:{gid}{whole}"));
    }
    let alone = join(&|d| !d.recursive && !d.shared);
    if !alone.is_empty() {
        commands.push(format!("chown {uid}:{gid}{alone}"));
    }
    let mut message = format!(
        "the server runs as user {uid}, group {gid}, and may not write its own files:{listed}\n"
    );
    if !commands.is_empty() {
        let command = commands.join(" && ");
        message.push_str(&format!(
            "Run this once as root where those directories are, then start the server again:\n  \
             {command}\n\
             In Docker, with the image and the name of this container:\n  \
             docker run --rm --user 0:0 --volumes-from CONTAINER --entrypoint sh IMAGE -c {}\n",
            // A second time: the shell this is typed in reads it before sh does.
            quote(&command)
        ));
    }
    for d in dirs.iter().filter(|d| d.shared) {
        message.push_str(&format!(
            "{} may hold other files, so no command here gives it away. Set \
             PAGEFIND_OUTPUT_DIR to a directory inside one that is user {uid}'s, or let \
             user {uid} write in it.\n",
            d.path.display()
        ));
    }
    message.push_str(
        "On Kubernetes, and to upgrade with servers running: docs/deployment/container-user.md",
    );
    message
}

/// Create `dir` if missing, then prove a file can be written in it.
fn dir_is_writable(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // `create_new` never opens, truncates or follows anything that exists, and
    // the nanosecond suffix keeps servers sharing a volume apart.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let probe = dir.join(format!(
        ".trovato-write-check-{}-{nanos}",
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    std::fs::remove_file(&probe)
}

impl Config {
    /// Load configuration from environment variables.
    ///
    /// **This is the one place in the process that reads the environment.**
    /// Everything downstream — request handlers, middleware, the gather
    /// over-fetch loop, the cron tasks — takes its values from the `Config` this
    /// produces or from the [`RuntimeConfig`] carried on `AppState`. That is what
    /// makes those components steerable by a caller, and what removed the last
    /// reason for a test to mutate a process-global.
    ///
    /// A one-line edge over `from_settings`, which holds the resolution.
    pub fn from_env() -> Result<Self> {
        Self::from_settings(&Settings {
            get: &env_lookup,
            get_os: &env_os_lookup,
        })
    }

    /// Where plugins are looked for, with the names allowed outside the bundled
    /// directory.
    pub fn plugin_path(&self) -> PluginPath {
        PluginPath::new(self.plugins_dirs.clone(), self.plugin_overrides.clone())
    }

    /// Resolve the configuration from an arbitrary settings source.
    ///
    /// Holds every setting name and every documented default, so a test can
    /// drive the whole resolution from an explicit map. `DATABASE_URL` is the
    /// only required setting; `PORT`, `DATABASE_MAX_CONNECTIONS` and `SMTP_PORT`
    /// are hard errors when present but unparseable, because silently serving on
    /// the wrong port is worse than refusing to start.
    pub(crate) fn from_settings(settings: &Settings<'_>) -> Result<Self> {
        let get = settings.get;

        let port = match get("PORT") {
            Some(raw) => raw.trim().parse().context("PORT must be a valid u16")?,
            None => 3000,
        };

        let database_url =
            get("DATABASE_URL").context("DATABASE_URL environment variable is required")?;

        let redis_url = get("REDIS_URL").unwrap_or_else(|| "redis://127.0.0.1:6379".to_string());

        let database_max_connections = match get("DATABASE_MAX_CONNECTIONS") {
            Some(raw) => raw
                .trim()
                .parse()
                .context("DATABASE_MAX_CONNECTIONS must be a valid u32")?,
            None => 10,
        };

        // PLUGINS_DIR, TEMPLATES_DIR and STATIC_DIR are search paths, not single
        // directories. Each is split on the platform path separator (`:` on
        // unix), so the historical single-directory value keeps parsing to a
        // one-element list and existing deployments are unaffected.
        let PluginPath {
            dirs: plugins_dirs,
            overrides: plugin_overrides,
        } = settings.plugin_path();
        let templates_dirs = settings.search_path("TEMPLATES_DIR", "./templates");
        let themes_dirs = settings.search_path("THEMES_DIR", "./themes");
        let static_dirs = settings.search_path("STATIC_DIR", "./static");
        // `DATA_DIR` moves both writable defaults under one directory; an
        // explicit `UPLOADS_DIR` or `PAGEFIND_OUTPUT_DIR` still wins.
        let data_dir = get("DATA_DIR").map(PathBuf::from);
        let pagefind_output_dir = get("PAGEFIND_OUTPUT_DIR")
            .map(PathBuf::from)
            .or_else(|| data_dir.as_ref().map(|d| d.join("pagefind")))
            .unwrap_or_else(|| {
                static_dirs
                    .first()
                    .cloned()
                    .unwrap_or_else(|| PathBuf::from("./static"))
                    .join("pagefind")
            });

        let uploads_dir = get("UPLOADS_DIR")
            .map(PathBuf::from)
            .or_else(|| data_dir.as_ref().map(|d| d.join("uploads")))
            .unwrap_or_else(|| PathBuf::from("./uploads"));

        let files_url = get("FILES_URL").unwrap_or_else(|| "/files".to_string());

        let file_storage = file_storage_from(get)?;

        // Note the empty default: no configured origins means no cross-origin
        // allowance, which `build_cors_layer` turns into a same-origin policy.
        let cors_allowed_origins = settings.csv("CORS_ALLOWED_ORIGINS", &[]);

        let cookie_same_site = get("COOKIE_SAME_SITE")
            .unwrap_or_else(|| "strict".to_string())
            .to_lowercase();

        let disabled_plugins = settings.csv("DISABLED_PLUGINS", &[]);

        // The operator override letting one named plugin reach one named
        // private/loopback destination. Empty ⇒ no plugin reaches one, as
        // before. A bad entry is a hard error, the same reasoning
        // TRUSTED_PROXIES below gets: a dropped entry would silently leave an
        // operator believing a plugin can reach a destination it cannot.
        let plugin_http_private_allow = crate::plugin_http_allow::PluginHttpAllow::parse(
            &get("PLUGIN_HTTP_PRIVATE_ALLOW").unwrap_or_default(),
        )
        .map_err(|e| anyhow::anyhow!("PLUGIN_HTTP_PRIVATE_ALLOW: {e}"))?;

        // The operator half of the double opt in for `mail.send-to-address`.
        // A bad entry is a hard error for the same reason as above: a dropped
        // entry would leave an operator believing a plugin can mail a guest.
        let plugin_mail_address_allow = crate::plugin_mail_allow::PluginMailAddressAllow::parse(
            &get("PLUGIN_MAIL_ADDRESS_ALLOW").unwrap_or_default(),
        )
        .map_err(|e| anyhow::anyhow!("PLUGIN_MAIL_ADDRESS_ALLOW: {e}"))?;

        let smtp_host = get("SMTP_HOST");

        let smtp_port = match get("SMTP_PORT") {
            Some(raw) => raw
                .trim()
                .parse()
                .context("SMTP_PORT must be a valid u16")?,
            None => 587,
        };

        let smtp_username = get("SMTP_USERNAME");
        let smtp_password = get("SMTP_PASSWORD");

        let smtp_encryption = get("SMTP_ENCRYPTION")
            .unwrap_or_else(|| "starttls".to_string())
            .to_lowercase();

        let smtp_from_email =
            get("SMTP_FROM_EMAIL").unwrap_or_else(|| "noreply@localhost".to_string());

        // Provider slots: one setting each. A bad value is a hard error, like
        // `COOKIE_SECURE`: a dropped entry would quietly leave mail on a
        // transport the operator did not choose.
        let slots = crate::slots::SlotChoices::from_settings(|k| get(k))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        // The forms the human check guards: a malformed id is a hard error
        // too, since a dropped one would leave that form unguarded.
        let human_check_forms =
            crate::services::human_check::forms_from_setting(get("HUMAN_CHECK_FORMS").as_deref())
                .map_err(|e| anyhow::anyhow!("HUMAN_CHECK_FORMS: {e}"))?;

        // A value that is not one of the words, or a byte limit the plugins
        // cannot carry, is a hard error naming the setting and the most it may be.
        let file_scan = crate::services::file_scan::FileScanConfig::from_settings(|k| get(k))?;

        let geocode_cache_days = parse_or(get, "GEOCODE_CACHE_DAYS", 30u32).clamp(1, 3650);

        let site_url = get("SITE_URL").unwrap_or_else(|| format!("http://localhost:{port}"));

        let site_url_aliases = parse_site_url_aliases(
            get("SITE_URL_ALIASES").as_deref().unwrap_or_default(),
            &site_url,
        )?;

        // The WebAuthn relying party. A wrong value is a hard error naming the
        // variable: a quietly dropped one would strand every registered passkey.
        let webauthn_rp_id = get("WEBAUTHN_RP_ID")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let webauthn_related_origins: Vec<String> = get("WEBAUTHN_RELATED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|o| o.trim().to_string())
            .filter(|o| !o.is_empty())
            .collect();
        if webauthn_rp_id.is_some() || !webauthn_related_origins.is_empty() {
            crate::services::webauthn::RelyingPartySettings::resolve(
                &site_url,
                webauthn_rp_id.as_deref(),
                &webauthn_related_origins,
            )?;
        }

        let gather_max_page_size = parse_or(get, "GATHER_MAX_PAGE_SIZE", 100);

        let language_negotiation_methods = settings.csv(
            "LANGUAGE_NEGOTIATION_METHODS",
            &["url_prefix", "accept_header"],
        );

        // Trusted proxies whose X-Forwarded-For is believed. Unset ⇒ trust none,
        // so no client can spoof its own address by default. A bad entry is a
        // hard error: dropping it would quietly stop trusting a real proxy.
        let trusted_proxies =
            crate::client_addr::TrustedProxies::parse(&get("TRUSTED_PROXIES").unwrap_or_default())
                .map_err(|e| anyhow::anyhow!("TRUSTED_PROXIES: {e}"))?;

        // What of a client address may be stored. Unset ⇒ `full`, as before.
        let client_ip_storage = crate::client_addr::ClientIpStorage::parse(
            &get("CLIENT_IP_STORAGE").unwrap_or_default(),
        )
        .map_err(|e| anyhow::anyhow!("CLIENT_IP_STORAGE: {e}"))?;

        // Whether the session cookie is Secure. Unset ⇒ `always`, as before.
        let cookie_secure = cookie_secure_from(
            get("COOKIE_SECURE").as_deref(),
            &site_url,
            &cookie_same_site,
        )?;

        let jwt_secret = get("JWT_SECRET");
        let encryption_key = parse_encryption_key(get("ENCRYPTION_KEY").as_deref())?;

        let shutdown_timeout = Duration::from_secs(parse_or(get, "SHUTDOWN_TIMEOUT_SECS", 30));
        // Strict: a typo must not quietly turn a single server into one that
        // waits, not ready, for a migration nobody runs.
        let migrate_on_start = match get("MIGRATE_ON_START")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("" | "1" | "true" | "yes" | "on") => true,
            Some("0" | "false" | "no" | "off") => false,
            Some(other) => anyhow::bail!("MIGRATE_ON_START must be true or false, not {other:?}"),
        };
        // Strict, as `MIGRATE_ON_START` is: a typo here must not quietly leave
        // a ported site's unregistered files servable to anyone.
        let serve_unmanaged_files = match get("SERVE_UNMANAGED_FILES")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("" | "1" | "true" | "yes" | "on") => true,
            Some("0" | "false" | "no" | "off") => false,
            Some(other) => {
                anyhow::bail!("SERVE_UNMANAGED_FILES must be true or false, not {other:?}")
            }
        };
        let default_drain = if get("KUBERNETES_SERVICE_HOST").is_some() {
            5
        } else {
            0
        };
        let shutdown_drain =
            Duration::from_secs(parse_or(get, "SHUTDOWN_DRAIN_SECS", default_drain));
        // A value that is set but not Unicode is refused, as the switch itself
        // refuses it, rather than read as unset and so as AI on.
        let ai_operator = match get("TROVATO_AI") {
            Some(value) => value,
            None if (settings.get_os)("TROVATO_AI").is_some() => {
                anyhow::bail!("invalid TROVATO_AI: the value is not valid Unicode")
            }
            None => "on".to_string(),
        };
        let health_token = get("HEALTH_TOKEN").filter(|t| !t.trim().is_empty());
        // The probes have no rate limit, so the token must not be guessable.
        if let Some(token) = &health_token
            && token.len() < MIN_HEALTH_TOKEN_LEN
        {
            anyhow::bail!(
                "HEALTH_TOKEN must be at least {MIN_HEALTH_TOKEN_LEN} characters \
                 (for example `openssl rand -hex 32`)"
            );
        }

        let metrics_token = get("METRICS_TOKEN").filter(|t| !t.trim().is_empty());
        // A token that opens `/metrics` from anywhere must not be guessable:
        // only the page rate limit stands in the way.
        if let Some(token) = &metrics_token
            && token.len() < MIN_HEALTH_TOKEN_LEN
        {
            anyhow::bail!(
                "METRICS_TOKEN must be at least {MIN_HEALTH_TOKEN_LEN} characters \
                 (for example `openssl rand -hex 32`)"
            );
        }

        // A bad tile address stops startup, as a bad proxy list does: a map
        // that silently loads nothing is harder to find than a refusal.
        let map_tiles =
            crate::display::map::MapTiles::from_lookup(get).map_err(|e| anyhow::anyhow!(e))?;

        let runtime = RuntimeConfig {
            static_dirs,
            pagefind_output_dir,
            cron_key: resolve_cron_key(get("CRON_KEY")),
            security_headers: crate::middleware::SecurityHeaders::from_lookup(get)
                .with_tile_origin(
                    map_tiles
                        .as_ref()
                        .map(crate::display::map::MapTiles::origin),
                ),
            map_tiles,
            tenant_resolution: crate::middleware::TenantResolution::from_lookup(get),
            // Normalised exactly as a request's `Host` is, so the two compare
            // equal; a value that is not a hostname at all (an IP literal,
            // say) never matches a request and is treated as unset.
            network_host: get("NETWORK_HOST")
                .and_then(|h| crate::models::tenant::normalize_host(&h)),
            base_domain: get("BASE_DOMAIN").and_then(|h| crate::models::tenant::normalize_host(&h)),
            domain_check_secret: get("DOMAIN_CHECK_SECRET").filter(|t| !t.trim().is_empty()),
            slow_request_threshold_ms: parse_or(get, "QUERY_SLOW_THRESHOLD_MS", 100),
            server_timing: crate::middleware::ServerTimingDetail::from_setting(
                get("SERVER_TIMING").as_deref(),
            ),
            data_export_part_max_bytes: parse_or(
                get,
                "DATA_EXPORT_PART_MAX_BYTES",
                256 * 1024 * 1024_usize,
            )
            .max(1),
            data_export_retention_hours: parse_or(get, "DATA_EXPORT_RETENTION_HOURS", 168_u32)
                .max(1),
            profile_fingerprints: false,
            metrics_token,
            write_probe: parse_bool_or(get, "WRITE_PROBE", false),
            security_audit_retention_days: crate::audit::retention_days_from(
                get("SECURITY_AUDIT_RETENTION_DAYS").as_deref(),
            ),
            client_ip_storage,
            cookie_secure,
            system_log_retention_days: parse_or(
                get,
                "SYSTEM_LOG_RETENTION_DAYS",
                crate::system_log::DEFAULT_RETENTION_DAYS,
            ),
            system_log_max_rows: parse_or(
                get,
                "SYSTEM_LOG_MAX_ROWS",
                crate::system_log::DEFAULT_MAX_ROWS,
            ),
            erasure_ledger_retention_days: parse_or(
                get,
                "ERASURE_LEDGER_RETENTION_DAYS",
                crate::services::user_erasure::DEFAULT_LEDGER_RETENTION_DAYS,
            )
            .max(1),
            site_url: site_url.clone(),
            site_url_aliases: site_url_aliases.clone(),
            gather_access: crate::gather::GatherAccessConfig::from_lookup(get),
            // 30 days.
            search_expand_cache_ttl: parse_or(get, "CACHE_TTL_SEARCH_EXPAND", 2_592_000),
            update_check_enabled: !crate::update_status::env_disables_check(
                get("UPDATE_CHECK").as_deref(),
            ),
            update_check_endpoint: get("UPDATE_CHECK_ENDPOINT")
                .unwrap_or_else(|| crate::update_status::DEFAULT_RELEASE_ENDPOINT.to_string()),
            update_check_interval_secs: parse_or(
                get,
                "UPDATE_CHECK_INTERVAL_SECS",
                crate::update_status::DEFAULT_CHECK_INTERVAL_SECS,
            ),
            cron_interval_override: get("CRON_INTERVAL_SECS")
                .filter(|raw| !raw.trim().is_empty())
                .map(|raw| raw.trim().parse::<u64>())
                .transpose()
                .context("CRON_INTERVAL_SECS must be a valid non-negative integer")?,
            queue_site_cap: get("QUEUE_SITE_CONCURRENCY_CAP")
                .filter(|raw| !raw.trim().is_empty())
                .map(|raw| raw.trim().parse::<usize>())
                .transpose()
                .context("QUEUE_SITE_CONCURRENCY_CAP must be a positive integer")?,
            site_cache_share: match get(crate::cache::site_share::SHARE_ENV)
                .filter(|raw| !raw.trim().is_empty())
            {
                None => None,
                Some(raw) => Some(crate::cache::site_share::parse_percent(&raw).with_context(
                    || {
                        format!(
                            "{} must be a percentage from 1 to 100",
                            crate::cache::site_share::SHARE_ENV
                        )
                    },
                )?),
            },
            edge_cache: crate::middleware::EdgeCacheConfig::from_lookup(get)?,
            upload_max_file_size: upload_ceiling_from(get)?,
            page_cache: crate::cache::page::PageCacheConfig::from_lookup(get)?,
            timer_overrides: crate::timer::TimerOverrides::from_lookup(get)?,
            serve_unmanaged_files,
        };

        Ok(Self {
            port,
            database_url,
            redis_url,
            database_max_connections,
            plugins_dirs,
            plugin_overrides,
            uploads_dir,
            files_url,
            file_storage,
            cors_allowed_origins,
            cookie_same_site,
            disabled_plugins,
            plugin_http_private_allow,
            plugin_mail_address_allow,
            smtp_host,
            smtp_port,
            smtp_username,
            smtp_password,
            smtp_encryption,
            smtp_from_email,
            slots,
            human_check_forms,
            file_scan,
            geocode_cache_days,
            site_url,
            site_url_aliases,
            webauthn_rp_id,
            webauthn_related_origins,
            gather_max_page_size,
            language_negotiation_methods,
            templates_dirs,
            themes_dirs,
            trusted_proxies,
            jwt_secret,
            encryption_key,
            shutdown_timeout,
            migrate_on_start,
            shutdown_drain,
            health_token,
            ai_operator,
            mail: MailConfig::from_lookup(get),
            message: MessageConfig::from_lookup(get),
            runtime,
            cache: CacheConfig::from_lookup(get),
        })
    }
}

impl Config {
    /// The SMTP configuration without its secrets, for display.
    pub fn smtp_summary(&self) -> SmtpSummary {
        SmtpSummary {
            host: self.smtp_host.clone(),
            port: self.smtp_port,
            encryption: self.smtp_encryption.clone(),
            from: self.smtp_from_email.clone(),
            username_set: self.smtp_username.as_deref().is_some_and(|u| !u.is_empty()),
            password_set: self.smtp_password.as_deref().is_some_and(|p| !p.is_empty()),
        }
    }
}

/// The parsed `ENCRYPTION_KEY`: 32 raw bytes whose `Debug` never prints them,
/// because `Config` is `Debug` and a config dump must not leak the key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EncryptionKey([u8; 32]);

impl EncryptionKey {
    /// The raw key bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for EncryptionKey {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for EncryptionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EncryptionKey(<redacted>)")
    }
}

/// Parse `ENCRYPTION_KEY` (B350) into 32 raw bytes.
///
/// Accepts 64 hex characters or the base64 (standard or URL-safe, padded or
/// not) encoding of 32 bytes. Unset is `Ok(None)`; set but empty is an error — encryption at rest stays
/// off. Present but not decodable to exactly 32 bytes either way is an error
/// naming both forms, since a malformed value that quietly disabled
/// encryption would be the one failure mode nobody would notice at
/// deployment time.
fn parse_encryption_key(raw: Option<&str>) -> Result<Option<EncryptionKey>> {
    let Some(raw) = raw.map(str::trim) else {
        return Ok(None);
    };
    let bytes = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
        hex::decode(raw).ok()
    } else {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(raw)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(raw))
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(raw))
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw))
            .ok()
    };
    match bytes {
        Some(bytes) if bytes.len() == 32 => {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            Ok(Some(EncryptionKey(key)))
        }
        _ => anyhow::bail!(
            "ENCRYPTION_KEY must be 32 bytes, given as 64 hex characters or the base64 \
             encoding of 32 bytes (for example `openssl rand -hex 32`)"
        ),
    }
}

/// `FILE_STORAGE` and, for `s3`, the `S3_*` settings.
///
/// Unset or `local` keeps files in `UPLOADS_DIR`. `s3` requires `S3_BUCKET`;
/// any other value is refused, because a typo silently falling back to a
/// local directory would store uploads on one server's disk.
fn file_storage_from(get: Lookup<'_>) -> Result<crate::file::StorageConfig> {
    use crate::file::{S3Config, StorageConfig};
    let set = |name: &str| {
        get(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    match set("FILE_STORAGE")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("local") => Ok(StorageConfig::Local),
        Some("s3") => {
            let bucket = set("S3_BUCKET").context("FILE_STORAGE=s3 requires S3_BUCKET")?;
            let allow_http = match set("S3_ALLOW_HTTP").as_deref() {
                None | Some("false" | "0") => false,
                Some("true" | "1") => true,
                Some(other) => anyhow::bail!("S3_ALLOW_HTTP must be true or false, not {other:?}"),
            };
            Ok(StorageConfig::S3(S3Config {
                bucket,
                region: set("S3_REGION"),
                endpoint: set("S3_ENDPOINT"),
                prefix: set("S3_PREFIX"),
                allow_http,
            }))
        }
        Some(other) => anyhow::bail!("FILE_STORAGE must be local or s3, not {other:?}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod search_path_tests {
    use super::split_search_path_value;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    // --- Search-path parsing ---

    /// Parse a search-path value the way the env edge would, from an explicit
    /// string instead of from a variable nobody else in the binary can see
    /// change.
    fn parse(value: &str) -> Vec<PathBuf> {
        split_search_path_value(Some(OsStr::new(value)), "./plugins")
    }

    /// `split_search_path` is the compatibility hinge for PLUGINS_DIR,
    /// TEMPLATES_DIR and STATIC_DIR: all three used to be single directories, so
    /// a plain value must still parse to exactly one entry.
    ///
    /// Separators are written literally, matching the unix hosts this project
    /// builds and ships on.
    #[test]
    fn search_path_parsing() {
        // Unset falls back to the documented default.
        assert_eq!(
            split_search_path_value(None, "./plugins"),
            vec![PathBuf::from("./plugins")]
        );

        // A single directory stays a single entry (the pre-existing behaviour).
        assert_eq!(parse("/srv/plugins"), vec![PathBuf::from("/srv/plugins")]);

        // Multiple entries split in order, which is what lets an app append its
        // own directory after the kernel's.
        assert_eq!(
            parse("/srv/plugins:/opt/app/plugins"),
            vec![
                PathBuf::from("/srv/plugins"),
                PathBuf::from("/opt/app/plugins"),
            ]
        );

        // Empty segments are dropped rather than becoming a silent "current
        // directory" entry, so a trailing or doubled separator is harmless.
        assert_eq!(parse("/srv/plugins::"), vec![PathBuf::from("/srv/plugins")]);
        assert_eq!(parse(":/srv/plugins"), vec![PathBuf::from("/srv/plugins")]);

        // A value with nothing usable in it falls back to the default.
        assert_eq!(parse(":"), vec![PathBuf::from("./plugins")]);
        assert_eq!(parse(""), vec![PathBuf::from("./plugins")]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod config_tests {
    use super::*;
    use std::collections::HashMap;

    /// Resolve a whole [`Config`] from an explicit settings map.
    ///
    /// This is what makes every setting name and every documented default
    /// assertable without touching the process environment — and, transitively,
    /// what let the last environment-mutating test in the workspace go away.
    fn config_from(pairs: &[(&str, &str)]) -> Result<Config> {
        let settings: HashMap<&str, &str> = pairs.iter().copied().collect();
        let get = |name: &str| settings.get(name).map(|v| (*v).to_string());
        let get_os = |name: &str| settings.get(name).map(std::ffi::OsString::from);
        Config::from_settings(&Settings {
            get: &get,
            get_os: &get_os,
        })
    }

    /// The one required setting, so the happy path below can stay terse.
    fn with_db(extra: &[(&str, &str)]) -> Config {
        let mut pairs = vec![("DATABASE_URL", "postgres://localhost/x")];
        pairs.extend_from_slice(extra);
        config_from(&pairs).expect("config resolves")
    }
    /// `CRON_KEY` (B376): unset, empty or the retired example value
    /// means no key, so HTTP cron is disabled; anything else is the key.
    #[test]
    fn cron_key_resolves_to_none_unless_a_real_one_is_set() {
        for raw in [None, Some(""), Some("default-cron-key")] {
            let config = match raw {
                Some(raw) => with_db(&[("CRON_KEY", raw)]),
                None => with_db(&[]),
            };
            assert_eq!(config.runtime.cron_key, None, "{raw:?}");
        }
        assert_eq!(
            with_db(&[("CRON_KEY", "k3y")]).runtime.cron_key.as_deref(),
            Some("k3y")
        );
        // Only the three cases above are retired; no strength rule applies.
        assert_eq!(
            with_db(&[("CRON_KEY", "  ")]).runtime.cron_key.as_deref(),
            Some("  ")
        );
    }

    /// Text message limits (B318): the documented defaults, `0` for no limit,
    /// and a sender with a control character is dropped.
    #[test]
    fn message_limits_and_sender_settings() {
        let d = with_db(&[]).message;
        assert_eq!(
            (d.daily_limit, d.recipient_hourly_limit, d.max_attempts),
            (200, 5, 12)
        );
        assert_eq!(d.sender, None);
        let c = with_db(&[
            ("MESSAGE_DAILY_LIMIT", "0"),
            ("MESSAGE_RECIPIENT_HOURLY_LIMIT", "-3"),
            ("MESSAGE_SENDER", " MyBlog "),
        ])
        .message;
        assert_eq!(c.daily_limit, 0);
        assert_eq!(
            c.recipient_hourly_limit, 5,
            "a negative limit is the default"
        );
        assert_eq!(
            with_db(&[("MESSAGE_MAX_ATTEMPTS", "2147483648")])
                .message
                .max_attempts,
            12
        );
        assert_eq!(c.sender.as_deref(), Some("MyBlog"));
        assert_eq!(with_db(&[("MESSAGE_SENDER", "a\nb")]).message.sender, None);
    }

    /// The tile server: OpenStreetMap's unset, off when empty, and a bad
    /// address stops startup naming the setting. The policy a map page gets
    /// carries the origin of the server in use.
    #[test]
    fn map_tiles_are_read_once_and_a_bad_address_stops_startup() {
        let default = with_db(&[]);
        let tiles = default
            .runtime
            .map_tiles
            .as_ref()
            .expect("maps on by default");
        assert_eq!(tiles.origin(), "https://tile.openstreetmap.org");
        assert!(with_db(&[("MAP_TILE_URL", "")]).runtime.map_tiles.is_none());
        let mine = with_db(&[
            ("MAP_TILE_URL", "https://tiles.example.org/{z}/{x}/{y}.png"),
            ("MAP_TILE_ATTRIBUTION", "Example"),
        ]);
        assert_eq!(
            mine.runtime
                .map_tiles
                .as_ref()
                .map(crate::display::map::MapTiles::origin),
            Some("https://tiles.example.org")
        );
        for bad in [
            "http://tile.openstreetmap.org/{z}/{x}/{y}.png",
            "https://tile.openstreetmap.org/{z}/{x}.png",
        ] {
            let err = config_from(&[
                ("DATABASE_URL", "postgres://localhost/x"),
                ("MAP_TILE_URL", bad),
            ])
            .expect_err("a bad tile address is refused");
            assert!(err.to_string().contains("MAP_TILE_URL"), "{err:#}");
        }
    }

    /// `TROVATO_AI`: unset is on; a value that is set but not Unicode fails
    /// startup instead of being read as unset, which would turn AI on.
    #[cfg(unix)]
    #[test]
    fn ai_operator_setting_refuses_a_non_unicode_value() {
        use std::os::unix::ffi::OsStringExt;
        assert_eq!(with_db(&[]).ai_operator, "on");
        assert_eq!(with_db(&[("TROVATO_AI", "off")]).ai_operator, "off");
        let get =
            |name: &str| (name == "DATABASE_URL").then(|| "postgres://localhost/x".to_string());
        let get_os = |name: &str| match name {
            "DATABASE_URL" => Some(std::ffi::OsString::from("postgres://localhost/x")),
            "TROVATO_AI" => Some(std::ffi::OsString::from_vec(b"of\xfff".to_vec())),
            _ => None,
        };
        let err = Config::from_settings(&Settings {
            get: &get,
            get_os: &get_os,
        })
        .expect_err("a non-Unicode TROVATO_AI is refused");
        assert!(err.to_string().contains("TROVATO_AI"), "{err:#}");
    }

    /// `CRON_INTERVAL_SECS` (B178): unset or empty leaves the site setting in
    /// charge; a number, `0` included, overrides it; anything else fails
    /// startup rather than being read as off.
    #[test]
    fn cron_interval_override_setting() {
        assert_eq!(with_db(&[]).runtime.cron_interval_override, None);
        assert_eq!(
            with_db(&[("CRON_INTERVAL_SECS", "")])
                .runtime
                .cron_interval_override,
            None
        );
        assert_eq!(
            with_db(&[("CRON_INTERVAL_SECS", "0")])
                .runtime
                .cron_interval_override,
            Some(0)
        );
        assert_eq!(
            with_db(&[("CRON_INTERVAL_SECS", " 120 ")])
                .runtime
                .cron_interval_override,
            Some(120)
        );
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("CRON_INTERVAL_SECS", "5m"),
        ])
        .expect_err("a non-number fails")
        .to_string();
        assert!(err.contains("CRON_INTERVAL_SECS"), "{err}");
    }

    /// A blank signing key is no key: the webhook stays off (404) rather than
    /// accepting HMACs under "", which anyone can compute. The key is trimmed,
    /// and `Debug` never prints it.
    #[test]
    fn the_webhook_signing_key_is_trimmed_and_a_blank_one_is_unset() {
        assert_eq!(with_db(&[]).mail.webhook_signing_key, None);
        for blank in ["", "   ", "\t\n"] {
            assert_eq!(
                with_db(&[("MAIL_WEBHOOK_SIGNING_KEY", blank)])
                    .mail
                    .webhook_signing_key,
                None,
                "a blank key {blank:?} must leave the webhook off"
            );
        }
        let config = with_db(&[("MAIL_WEBHOOK_SIGNING_KEY", "  key-abc-123 \n")]);
        assert_eq!(
            config.mail.webhook_signing_key,
            Some(WebhookKey("key-abc-123".to_string()))
        );
        let debug = format!("{:?}", config.mail);
        assert!(
            !debug.contains("key-abc-123"),
            "Debug printed the key: {debug}"
        );
        assert!(debug.contains("WebhookKey(..)"), "{debug}");
    }

    /// The drain defaults to a Kubernetes endpoint update only under Kubernetes;
    /// an explicit value wins either way. `MIGRATE_ON_START` reads strictly:
    /// a value that is not a boolean fails startup.
    #[test]
    fn drain_and_migrate_on_start_settings() {
        let k8s = ("KUBERNETES_SERVICE_HOST", "10.0.0.1");
        assert_eq!(with_db(&[k8s]).shutdown_drain, Duration::from_secs(5));
        assert_eq!(
            with_db(&[k8s, ("SHUTDOWN_DRAIN_SECS", "0")]).shutdown_drain,
            Duration::ZERO
        );
        assert_eq!(
            with_db(&[("SHUTDOWN_DRAIN_SECS", "7")]).shutdown_drain,
            Duration::from_secs(7)
        );
        assert!(!with_db(&[("MIGRATE_ON_START", "false")]).migrate_on_start);
        assert!(with_db(&[("MIGRATE_ON_START", "true")]).migrate_on_start);
        assert!(with_db(&[("MIGRATE_ON_START", "")]).migrate_on_start);
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("MIGRATE_ON_START", "ture"),
        ])
        .expect_err("a typo fails")
        .to_string();
        assert!(
            err.contains("MIGRATE_ON_START") && err.contains("ture"),
            "{err}"
        );
        let token = "0123456789abcdef0123456789abcdef";
        assert!(
            config_from(&[
                ("DATABASE_URL", "postgres://localhost/x"),
                ("HEALTH_TOKEN", &token[1..])
            ])
            .is_err(),
            "31 characters is too short"
        );
        assert_eq!(
            with_db(&[("HEALTH_TOKEN", token)]).health_token.as_deref(),
            Some(token)
        );
        assert!(with_db(&[("HEALTH_TOKEN", " ")]).health_token.is_none());
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("METRICS_TOKEN", &token[1..]),
        ])
        .expect_err("a 31 character metrics token is too short");
        assert!(err.to_string().contains("METRICS_TOKEN"), "{err}");
        assert_eq!(
            with_db(&[("METRICS_TOKEN", token)])
                .runtime
                .metrics_token
                .as_deref(),
            Some(token)
        );
        assert!(!with_db(&[]).runtime.write_probe);
        assert!(with_db(&[("WRITE_PROBE", "true")]).runtime.write_probe);
        for blank in ["", " "] {
            assert!(
                with_db(&[("METRICS_TOKEN", blank)])
                    .runtime
                    .metrics_token
                    .is_none(),
                "{blank:?}"
            );
        }
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("HEALTH_TOKEN", "t0ken"),
        ])
        .expect_err("a short token fails")
        .to_string();
        assert!(err.contains("HEALTH_TOKEN"), "{err}");
    }

    /// A bad `TRUSTED_PROXIES` entry or `CLIENT_IP_STORAGE` value refuses to
    /// start, naming the setting and the value, rather than being dropped.
    #[test]
    fn a_bad_proxy_range_or_storage_value_fails_startup() {
        let base = ("DATABASE_URL", "postgres://localhost/x");
        let err = config_from(&[base, ("TRUSTED_PROXIES", "10.0.0.1, 10.0.0.0/33")])
            .expect_err("a bad CIDR fails")
            .to_string();
        assert!(
            err.contains("TRUSTED_PROXIES") && err.contains("10.0.0.0/33"),
            "{err}"
        );
        let err = config_from(&[base, ("CLIENT_IP_STORAGE", "hashed")])
            .expect_err("an unknown storage value fails")
            .to_string();
        assert!(
            err.contains("CLIENT_IP_STORAGE") && err.contains("hashed"),
            "{err}"
        );
    }

    /// `DATA_DIR` unset leaves both writable defaults where they have always
    /// been.
    #[test]
    fn data_dir_unset_keeps_the_defaults() {
        let config = with_db(&[]);
        assert_eq!(config.uploads_dir, PathBuf::from("./uploads"));
        assert_eq!(
            config.runtime.pagefind_output_dir,
            PathBuf::from("./static/pagefind")
        );
    }

    /// `DATA_DIR` set moves uploads and the search index under it.
    #[test]
    fn data_dir_moves_uploads_and_the_search_index() {
        let config = with_db(&[("DATA_DIR", "/data")]);
        assert_eq!(config.uploads_dir, PathBuf::from("/data/uploads"));
        assert_eq!(
            config.runtime.pagefind_output_dir,
            PathBuf::from("/data/pagefind")
        );
    }

    /// An explicit `UPLOADS_DIR` or `PAGEFIND_OUTPUT_DIR` wins over `DATA_DIR`.
    #[test]
    fn explicit_dirs_win_over_data_dir() {
        let config = with_db(&[
            ("DATA_DIR", "/data"),
            ("UPLOADS_DIR", "/up"),
            ("PAGEFIND_OUTPUT_DIR", "/pf"),
        ]);
        assert_eq!(config.uploads_dir, PathBuf::from("/up"));
        assert_eq!(config.runtime.pagefind_output_dir, PathBuf::from("/pf"));
    }

    /// A directory that cannot be created is reported, not fatal.
    #[test]
    fn unwritable_dir_is_an_error_not_a_panic() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("plain-file");
        std::fs::write(&file, b"").expect("file");
        assert!(dir_is_writable(&file.join("sub")).is_err());
        assert!(dir_is_writable(&tmp.path().join("a/b")).is_ok());
    }

    /// A volume a server running as root wrote: the message names each
    /// directory, whose it is, and one command that hands all of them over.
    #[test]
    fn foreign_directories_are_named_with_the_command_that_gives_them() {
        let dir = |path: &str, setting, recursive, exists| ForeignDir {
            path: path.into(),
            setting,
            recursive,
            exists,
            shared: false,
            owner: (0, 0),
        };
        let message = foreign_dirs_message(
            &[
                dir("/shared/uploads", "UPLOADS_DIR", true, true),
                dir("/shared/it's here", "PAGEFIND_OUTPUT_DIR", true, false),
                dir("/shared", "PAGEFIND_OUTPUT_DIR (beside)", false, true),
            ],
            10001,
            10002,
        );
        for part in [
            "runs as user 10001, group 10002",
            "/shared/uploads (UPLOADS_DIR) belongs to user 0, group 0",
            "does not exist, in a directory of user 0, group 0",
            "mkdir -p '/shared/it'\\''s here' && \
             chown -R 10001:10002 /shared/uploads '/shared/it'\\''s here' && \
             chown 10001:10002 /shared\n",
        ] {
            assert!(message.contains(part), "no {part:?} in {message}");
        }
    }

    /// The command for Docker passes two shells, and a directory's name must
    /// reach the second as it is: nothing in it is run or expanded by the first.
    #[cfg(unix)]
    #[test]
    fn the_docker_command_survives_the_shell_it_is_typed_in() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let name = r#"a $HOME "b" `touch ran` $(touch ran) it's \ c"#;
        let path = tmp.path().join(name);
        let message = foreign_dirs_message(
            &[ForeignDir {
                path: path.clone(),
                setting: "UPLOADS_DIR",
                recursive: true,
                exists: false,
                shared: false,
                owner: (0, 0),
            }],
            10001,
            10001,
        );
        let line = message
            .lines()
            .find(|l| l.contains("docker run"))
            .expect("a docker line");
        // `docker` runs its last argument as the container's sh would, and the
        // chown, which needs root, is left out.
        let script = format!(
            "docker() {{ for a; do :; done; sh -c \"chown() {{ :; }}; $a\"; }}\n{}",
            line.trim()
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .current_dir(tmp.path())
            .output()
            .expect("sh runs");
        assert!(out.status.success(), "{out:?}");
        assert!(path.is_dir(), "{name:?} was not made by {line}");
        assert!(!tmp.path().join("ran").exists(), "the name was run");
    }

    /// Every mount is found, one of the same device and one with a space in its
    /// name among them, and nothing beside or under a mount is taken for one.
    #[cfg(unix)]
    #[test]
    fn a_mount_point_is_read_from_the_list_of_mounts() {
        let list = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
            40 22 8:1 /srv/a /data rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
            41 40 8:1 /srv/b /data/my\\040volume rw - ext4 /dev/sda1 rw\n";
        let has = |path: &str| lists_mount_point(list, std::path::Path::new(path));
        assert!(has("/data") && has("/data/my volume"));
        assert!(!has("/dat") && !has("/data/pagefind") && !has("/srv/a"));
    }

    /// The server does not start with a published index it cannot build again,
    /// be it the index or the directory beside it that another user owns, and
    /// starts with a warning while there is no index.
    #[cfg(unix)]
    #[test]
    fn a_published_index_that_cannot_be_rebuilt_is_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let data = tmp.path().canonicalize().expect("a real path");
        let config = with_db(&[("DATA_DIR", data.to_str().expect("UTF-8"))]);
        for dir in ["uploads", "pagefind"] {
            std::fs::create_dir(data.join(dir)).expect("its directories");
        }
        // Somebody else than who owns what this test made.
        let (uid, gid) = process_owner();
        let start = |denied: &std::path::Path| {
            check_dirs(&written_dirs(&config), (uid + 1, gid), &|dir| {
                if dir == denied {
                    Err(std::io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(())
                }
            })
        };
        start(&data).expect("no index yet: search alone is missing");
        std::fs::write(data.join("pagefind/pagefind-entry.json"), b"{}").expect("the entry");
        let beside = start(&data).expect_err("nowhere to build").to_string();
        let index = start(&data.join("pagefind"))
            .expect_err("nowhere to publish")
            .to_string();
        assert!(
            index.contains(&format!("chown -R {}:{gid} ", uid + 1)),
            "{index}"
        );
        // Not a volume's top: named, and not given away.
        assert!(
            beside.contains(&format!("{} (PAGEFIND_OUTPUT_DIR", data.display()))
                && beside.contains("Set PAGEFIND_OUTPUT_DIR")
                && !beside.contains("chown"),
            "{beside}"
        );
    }

    /// Only another user's directory is refused with a `chown`: one that is
    /// this user's own, or refused for another reason, is not.
    #[cfg(unix)]
    #[test]
    fn a_directory_of_this_user_is_not_called_foreign() {
        use std::io::{Error, ErrorKind};
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = |path: PathBuf, recursive| WrittenDir {
            path,
            setting: "UPLOADS_DIR",
            recursive,
            required: true,
        };
        let me = process_owner().0;
        let denied = Error::from(ErrorKind::PermissionDenied);
        let own = dir(tmp.path().join("uploads"), true);
        assert!(foreign_dir(&own, &denied, me).is_none());
        let root = dir("/".into(), true);
        assert!(foreign_dir(&root, &denied, me).is_none(), "never the root");
        let read_only = Error::from(ErrorKind::ReadOnlyFilesystem);
        assert!(foreign_dir(&dir("/etc".into(), true), &read_only, me).is_none());
        // Beside other programs' files, not a volume of its own.
        let beside = foreign_dir(&dir("/usr/bin".into(), false), &denied, me + 1);
        assert!(beside.expect("root's").shared);
        // An index at `/pagefind` is built in `/`, which is a mount and nobody's to give.
        let top = foreign_dir(&dir("/".into(), false), &denied, me + 1);
        assert!(top.expect("root's").shared);
    }

    /// Uploads in a directory need it; a search index only once there is one.
    #[test]
    fn a_published_index_has_to_be_writable_too() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let data = tmp.path().to_str().expect("a UTF-8 path").to_owned();
        let config = with_db(&[("DATA_DIR", &data)]);
        let required = |config: &Config| -> Vec<(&str, bool)> {
            let dirs = written_dirs(config);
            dirs.iter().map(|d| (d.setting, d.required)).collect()
        };
        let beside = "PAGEFIND_OUTPUT_DIR (the build directory beside it)";
        assert_eq!(
            required(&config),
            [
                ("UPLOADS_DIR", true),
                ("PAGEFIND_OUTPUT_DIR", false),
                (beside, false)
            ]
        );
        std::fs::create_dir(tmp.path().join("pagefind")).expect("the index");
        std::fs::write(tmp.path().join("pagefind/pagefind-entry.json"), b"{}").expect("the entry");
        assert!(required(&config)[1].1 && required(&config)[2].1);
        check_written_dirs(&config).expect("its own directories pass");
    }

    /// `PAGEFIND_OUTPUT_DIR` moves the index, say onto a volume every server
    /// shares, without moving the static directories.
    #[test]
    fn pagefind_output_dir_can_be_set() {
        let config = with_db(&[("PAGEFIND_OUTPUT_DIR", "/shared/pagefind")]);
        assert_eq!(
            config.runtime.pagefind_output_dir,
            PathBuf::from("/shared/pagefind")
        );
        assert_eq!(config.runtime.static_dirs, vec![PathBuf::from("./static")]);
    }

    /// BG16: files stay in `UPLOADS_DIR` unless `FILE_STORAGE=s3` says
    /// otherwise, and a store that cannot be what was meant refuses to start.
    #[test]
    fn file_storage_defaults_to_local_and_reads_the_s3_settings() {
        use crate::file::{S3Config, StorageConfig};
        assert_eq!(with_db(&[]).file_storage, StorageConfig::Local);
        assert_eq!(
            with_db(&[("FILE_STORAGE", "local")]).file_storage,
            StorageConfig::Local
        );
        let config = with_db(&[
            ("FILE_STORAGE", "S3"),
            ("S3_BUCKET", "trovato-files"),
            ("S3_REGION", "eu-central-1"),
            ("S3_ENDPOINT", "http://127.0.0.1:9000"),
            ("S3_PREFIX", "site-a"),
            ("S3_ALLOW_HTTP", "true"),
        ]);
        assert_eq!(
            config.file_storage,
            StorageConfig::S3(S3Config {
                bucket: "trovato-files".into(),
                region: Some("eu-central-1".into()),
                endpoint: Some("http://127.0.0.1:9000".into()),
                prefix: Some("site-a".into()),
                allow_http: true,
            })
        );
        let bare = with_db(&[("FILE_STORAGE", "s3"), ("S3_BUCKET", "b")]);
        assert_eq!(
            bare.file_storage,
            StorageConfig::S3(S3Config {
                bucket: "b".into(),
                region: None,
                endpoint: None,
                prefix: None,
                allow_http: false,
            })
        );
    }

    #[test]
    fn file_storage_refuses_what_it_cannot_honour() {
        let db = ("DATABASE_URL", "postgres://localhost/x");
        let err = |pairs: &[(&str, &str)]| {
            let mut all = vec![db];
            all.extend_from_slice(pairs);
            format!("{:#}", config_from(&all).expect_err("must refuse"))
        };
        assert!(err(&[("FILE_STORAGE", "s3")]).contains("S3_BUCKET"));
        assert!(err(&[("FILE_STORAGE", "s33")]).contains("FILE_STORAGE"));
        assert!(
            err(&[
                ("FILE_STORAGE", "s3"),
                ("S3_BUCKET", "b"),
                ("S3_ALLOW_HTTP", "yes")
            ])
            .contains("S3_ALLOW_HTTP")
        );
    }

    #[test]
    fn cookie_secure_never_is_read_and_always_is_the_default() {
        use crate::session::CookieSecure;
        assert_eq!(
            with_db(&[("COOKIE_SECURE", "always")])
                .runtime
                .cookie_secure,
            CookieSecure::Always
        );
        assert_eq!(
            with_db(&[("COOKIE_SECURE", " NEVER ")])
                .runtime
                .cookie_secure,
            CookieSecure::Never
        );
        // Plain HTTP LAN site: allowed.
        assert_eq!(
            with_db(&[
                ("COOKIE_SECURE", "never"),
                ("SITE_URL", "http://192.168.1.20:3000"),
            ])
            .runtime
            .cookie_secure,
            CookieSecure::Never
        );
    }

    #[test]
    fn cookie_secure_rejects_an_unknown_value() {
        for value in ["auto", "false", "yes"] {
            let err = config_from(&[("DATABASE_URL", "postgres://x"), ("COOKIE_SECURE", value)])
                .expect_err("an unknown COOKIE_SECURE must fail startup");
            assert!(err.to_string().contains("COOKIE_SECURE"), "got: {err}");
        }
    }

    #[test]
    fn cookie_secure_never_with_an_https_site_url_fails_startup() {
        for site_url in [
            "https://example.com",
            "HTTPS://example.com/",
            " https://lan.test",
        ] {
            let err = config_from(&[
                ("DATABASE_URL", "postgres://x"),
                ("COOKIE_SECURE", "never"),
                ("SITE_URL", site_url),
            ])
            .expect_err("never with an https SITE_URL must fail startup");
            let message = err.to_string();
            assert!(
                message.contains("COOKIE_SECURE=never") && message.contains("SITE_URL"),
                "got: {message}"
            );
        }
        // `always` with the same URL is fine.
        assert!(
            config_from(&[
                ("DATABASE_URL", "postgres://x"),
                ("COOKIE_SECURE", "always"),
                ("SITE_URL", "https://example.com"),
            ])
            .is_ok()
        );
    }

    #[test]
    fn cookie_secure_never_with_same_site_none_fails_startup() {
        let err = config_from(&[
            ("DATABASE_URL", "postgres://x"),
            ("COOKIE_SECURE", "never"),
            ("COOKIE_SAME_SITE", "None"),
        ])
        .expect_err("never with SameSite=None must fail startup");
        assert!(err.to_string().contains("COOKIE_SAME_SITE"), "got: {err}");
    }
    #[test]
    fn database_url_is_required() {
        let err = config_from(&[]).expect_err("no DATABASE_URL must fail");
        assert!(err.to_string().contains("DATABASE_URL"), "got: {err}");
    }

    /// Every documented default, asserted against a lookup that returns nothing.
    #[test]
    fn nothing_configured_yields_the_documented_defaults() {
        let config = with_db(&[]);
        assert_eq!(config.port, 3000);
        assert_eq!(config.redis_url, "redis://127.0.0.1:6379");
        assert_eq!(config.database_max_connections, 10);
        assert_eq!(config.plugins_dirs, vec![PathBuf::from("./plugins")]);
        assert_eq!(config.templates_dirs, vec![PathBuf::from("./templates")]);
        assert_eq!(config.uploads_dir, PathBuf::from("./uploads"));
        assert_eq!(config.files_url, "/files");
        assert!(config.cors_allowed_origins.is_empty());
        assert_eq!(config.cookie_same_site, "strict");
        assert!(config.disabled_plugins.is_empty());
        assert!(config.plugin_overrides.is_empty());
        assert_eq!(config.smtp_port, 587);
        assert_eq!(config.smtp_encryption, "starttls");
        assert_eq!(config.smtp_from_email, "noreply@localhost");
        assert_eq!(config.site_url, "http://localhost:3000");
        assert_eq!(config.gather_max_page_size, 100);
        assert_eq!(
            config.language_negotiation_methods,
            vec!["url_prefix".to_string(), "accept_header".to_string()]
        );
        assert_eq!(config.shutdown_timeout, Duration::from_secs(30));
        assert!(
            config.migrate_on_start,
            "unset MIGRATE_ON_START keeps migrating at start"
        );
        assert_eq!(
            config.shutdown_drain,
            Duration::ZERO,
            "no drain outside Kubernetes"
        );
        assert!(config.health_token.is_none());
        assert!(config.jwt_secret.is_none());
        assert!(config.encryption_key.is_none());
        // Unset TRUSTED_PROXIES must trust nothing (RATE-1), not everything.
        assert!(config.trusted_proxies.is_empty());
        // Unset CLIENT_IP_STORAGE keeps storing what it always did.
        assert_eq!(
            config.runtime.client_ip_storage,
            crate::client_addr::ClientIpStorage::Full
        );
        // Unset COOKIE_SECURE keeps the session cookie Secure.
        assert_eq!(
            config.runtime.cookie_secure,
            crate::session::CookieSecure::Always
        );

        // The values request handling reads.
        assert_eq!(config.runtime.static_dirs, vec![PathBuf::from("./static")]);
        assert_eq!(
            config.runtime.pagefind_output_dir,
            PathBuf::from("./static/pagefind")
        );
        assert_eq!(
            config.runtime.cron_key, None,
            "an unset CRON_KEY disables HTTP cron"
        );
        assert_eq!(config.runtime.slow_request_threshold_ms, 100);
        assert_eq!(
            config.runtime.security_audit_retention_days,
            crate::audit::DEFAULT_RETENTION_DAYS
        );
        assert_eq!(
            config.runtime.tenant_resolution,
            crate::middleware::TenantResolution::Default
        );
        assert_eq!(
            config.runtime.gather_access,
            crate::gather::GatherAccessConfig::default()
        );
    }

    /// `WEBAUTHN_RP_ID` and `WEBAUTHN_RELATED_ORIGINS` are unset by default, and
    /// then the relying party is exactly the one `SITE_URL` gives.
    #[test]
    fn webauthn_settings_default_to_the_site_url_relying_party() {
        let config = with_db(&[("SITE_URL", "https://example.com")]);
        assert_eq!(config.webauthn_rp_id, None);
        assert!(config.webauthn_related_origins.is_empty());
    }

    #[test]
    fn site_url_aliases_are_normalised_and_default_empty() {
        assert!(with_db(&[]).site_url_aliases.is_empty());
        let config = with_db(&[
            ("SITE_URL", "https://new.example.test"),
            (
                "SITE_URL_ALIASES",
                " Old.Example.Test:8443 , other.example.test,old.example.test",
            ),
        ]);
        assert_eq!(
            config.site_url_aliases,
            vec!["old.example.test", "other.example.test"]
        );
    }

    #[test]
    fn site_url_alias_equal_to_the_site_host_fails_startup() {
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("SITE_URL", "https://new.example.test."),
            ("SITE_URL_ALIASES", "new.example.test"),
        ])
        .expect_err("a trailing dot must not hide a looping alias");
        assert!(err.to_string().contains("SITE_URL_ALIASES"), "{err}");
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("SITE_URL", "https://new.example.test"),
            ("SITE_URL_ALIASES", "NEW.example.test"),
        ])
        .expect_err("a looping alias must fail startup");
        assert!(err.to_string().contains("SITE_URL_ALIASES"), "{err}");
        let err = config_from(&[
            ("DATABASE_URL", "postgres://localhost/x"),
            ("SITE_URL_ALIASES", "https://old.example.test"),
        ])
        .expect_err("a scheme must fail startup");
        assert!(err.to_string().contains("SITE_URL_ALIASES"), "{err}");
    }

    #[test]
    fn webauthn_settings_are_read_and_trimmed() {
        let config = with_db(&[
            ("SITE_URL", "https://new.example.test"),
            ("WEBAUTHN_RP_ID", " old.example.test "),
            (
                "WEBAUTHN_RELATED_ORIGINS",
                "https://new.example.test, https://www.new.example.test,",
            ),
        ]);
        assert_eq!(config.webauthn_rp_id.as_deref(), Some("old.example.test"));
        assert_eq!(
            config.webauthn_related_origins,
            vec![
                "https://new.example.test".to_string(),
                "https://www.new.example.test".to_string()
            ]
        );
    }

    /// Each bad value stops startup and the error names the variable.
    #[test]
    fn webauthn_settings_that_cannot_work_are_startup_errors() {
        let cases: [(&[(&str, &str)], &str); 4] = [
            (
                &[
                    ("SITE_URL", "https://new.example.test"),
                    ("WEBAUTHN_RP_ID", "old.example.test"),
                ],
                "WEBAUTHN_RP_ID",
            ),
            (
                &[
                    ("SITE_URL", "https://example.test"),
                    ("WEBAUTHN_RP_ID", "10.1.2.3"),
                    ("WEBAUTHN_RELATED_ORIGINS", "https://a.example.test"),
                ],
                "WEBAUTHN_RP_ID",
            ),
            (
                &[
                    ("SITE_URL", "https://example.test"),
                    ("WEBAUTHN_RELATED_ORIGINS", "http://a.example.test"),
                ],
                "WEBAUTHN_RELATED_ORIGINS",
            ),
            (
                &[
                    ("SITE_URL", "https://example.test"),
                    ("WEBAUTHN_RELATED_ORIGINS", "not an origin"),
                ],
                "WEBAUTHN_RELATED_ORIGINS",
            ),
        ];
        for (extra, variable) in cases {
            let mut pairs = vec![("DATABASE_URL", "postgres://localhost/x")];
            pairs.extend_from_slice(extra);
            let err = config_from(&pairs).expect_err("must refuse");
            assert!(err.to_string().contains(variable), "{extra:?}: {err}");
        }
    }

    /// `SITE_URL` defaults to the *configured* port, not the default port.
    #[test]
    fn site_url_default_follows_the_configured_port() {
        assert_eq!(
            with_db(&[("PORT", "8080")]).site_url,
            "http://localhost:8080"
        );
        assert_eq!(
            with_db(&[("PORT", "8080"), ("SITE_URL", "https://example.com")]).site_url,
            "https://example.com"
        );
    }

    /// The three settings that refuse to start rather than guess. Serving on the
    /// wrong port is worse than not serving.
    #[test]
    fn unparseable_scalars_are_startup_errors() {
        for (name, message) in [
            ("PORT", "PORT"),
            ("DATABASE_MAX_CONNECTIONS", "DATABASE_MAX_CONNECTIONS"),
            ("SMTP_PORT", "SMTP_PORT"),
        ] {
            let err = config_from(&[("DATABASE_URL", "postgres://localhost/x"), (name, "http")])
                .expect_err("{name} must be a startup error");
            assert!(err.to_string().contains(message), "got: {err}");
        }
    }

    /// Every search-path setting is a search path, not a single directory.
    #[test]
    fn search_path_settings_split() {
        let config = with_db(&[
            ("PLUGINS_DIR", "/srv/plugins:/opt/app/plugins"),
            ("TEMPLATES_DIR", "/srv/templates:/opt/app/templates"),
            ("STATIC_DIR", "/srv/static:/opt/app/static"),
        ]);
        assert_eq!(
            config.plugins_dirs,
            vec![
                PathBuf::from("/srv/plugins"),
                PathBuf::from("/opt/app/plugins")
            ]
        );
        assert_eq!(
            config.templates_dirs,
            vec![
                PathBuf::from("/srv/templates"),
                PathBuf::from("/opt/app/templates")
            ]
        );
        assert_eq!(
            config.runtime.static_dirs,
            vec![
                PathBuf::from("/srv/static"),
                PathBuf::from("/opt/app/static")
            ]
        );
        // The index goes under the base (first) static directory.
        assert_eq!(
            config.runtime.pagefind_output_dir,
            PathBuf::from("/srv/static/pagefind")
        );
    }

    /// Comma-separated lists drop empty entries rather than yielding blanks — a
    /// trailing comma is a typo, not a plugin named "".
    #[test]
    fn comma_separated_lists_drop_blanks() {
        let config = with_db(&[
            ("DISABLED_PLUGINS", "trovato_blog, ,trovato_search,"),
            ("PLUGIN_OVERRIDES", " ritrovo_importer,, notes "),
            ("LANGUAGE_NEGOTIATION_METHODS", "cookie , url_prefix"),
        ]);
        assert_eq!(
            config.disabled_plugins,
            vec!["trovato_blog", "trovato_search"]
        );
        assert_eq!(config.plugin_overrides, vec!["ritrovo_importer", "notes"]);
        assert_eq!(config.plugin_path().overrides, config.plugin_overrides);
        assert_eq!(
            config.language_negotiation_methods,
            vec!["cookie", "url_prefix"]
        );
    }

    /// Each setting the runtime used to re-read is now resolved here, under its
    /// documented name.
    #[test]
    fn runtime_settings_are_resolved_under_their_documented_names() {
        let config = with_db(&[
            ("CRON_KEY", "s3cret"),
            ("QUERY_SLOW_THRESHOLD_MS", "250"),
            ("SECURITY_AUDIT_RETENTION_DAYS", "30"),
            ("TENANT_RESOLUTION_METHOD", "header"),
            ("GATHER_ACCESS_MAX_SCAN", "77"),
            ("TRUSTED_PROXIES", "127.0.0.1, 10.0.0.0/8"),
            ("CLIENT_IP_STORAGE", "truncated"),
            ("JWT_SECRET", "0123456789abcdef0123456789abcdef"),
            ("SHUTDOWN_TIMEOUT_SECS", "5"),
        ]);
        assert_eq!(config.runtime.cron_key.as_deref(), Some("s3cret"));
        assert_eq!(config.runtime.slow_request_threshold_ms, 250);
        assert_eq!(config.runtime.security_audit_retention_days, 30);
        assert_eq!(
            config.runtime.tenant_resolution,
            crate::middleware::TenantResolution::Header
        );
        assert_eq!(config.runtime.gather_access.max_scan, 77);
        assert_eq!(config.trusted_proxies.len(), 2);
        assert_eq!(
            config.runtime.client_ip_storage,
            crate::client_addr::ClientIpStorage::Truncated
        );
        assert_eq!(
            config.jwt_secret.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(config.shutdown_timeout, Duration::from_secs(5));
    }

    /// A zero-day retention window would prune the entire audit stream, so it
    /// falls back rather than being honoured.
    #[test]
    fn a_non_positive_retention_window_falls_back() {
        for bad in ["0", "-30", "forever"] {
            assert_eq!(
                with_db(&[("SECURITY_AUDIT_RETENTION_DAYS", bad)])
                    .runtime
                    .security_audit_retention_days,
                crate::audit::DEFAULT_RETENTION_DAYS,
                "{bad:?} must not shorten retention"
            );
        }
    }

    /// The environment edge itself: that `Config::from_env` reads the real
    /// process environment, and reads it under the names `from_settings` uses.
    ///
    /// The only test in the workspace that mutates the environment. Everything
    /// else drives `from_settings` with an explicit map, which is why this can be
    /// one narrow test rather than a pattern. It goes through `EnvGuard`, so the
    /// write is serialized against every other mutation in the process and is
    /// restored on drop even if an assert below fails.
    #[test]
    fn from_env_reads_the_process_environment() {
        let mut env = trovato_test_utils::env::EnvGuard::new();
        env.set("DATABASE_URL", "postgres://localhost/from_env_probe");
        env.set("CRON_KEY", "from-the-environment");
        env.set("STATIC_DIR", "/srv/from_env_probe");

        let config = Config::from_env().expect("config resolves from the environment");
        assert_eq!(config.database_url, "postgres://localhost/from_env_probe");
        assert_eq!(
            config.runtime.cron_key.as_deref(),
            Some("from-the-environment")
        );
        assert_eq!(
            config.runtime.static_dirs,
            vec![PathBuf::from("/srv/from_env_probe")]
        );
    }

    /// `PLUGIN_MAIL_ADDRESS_ALLOW` unset grants no plugin the right to mail an
    /// address it supplies.
    #[test]
    fn plugin_mail_address_allow_defaults_empty() {
        assert!(with_db(&[]).plugin_mail_address_allow.is_empty());
    }

    /// Named plugins are carried on the config.
    #[test]
    fn plugin_mail_address_allow_parses_names() {
        let config = with_db(&[("PLUGIN_MAIL_ADDRESS_ALLOW", "booking, contact_form")]);
        assert!(config.plugin_mail_address_allow.allows("booking"));
        assert!(config.plugin_mail_address_allow.allows("contact_form"));
        assert!(!config.plugin_mail_address_allow.allows("other"));
    }

    /// A malformed entry refuses startup naming the setting and the entry.
    #[test]
    fn plugin_mail_address_allow_malformed_entry_refuses_startup() {
        let err = config_from(&[
            ("DATABASE_URL", "postgres://x"),
            ("PLUGIN_MAIL_ADDRESS_ALLOW", "booking,Not A Plugin"),
        ])
        .expect_err("a malformed entry must fail startup");
        let message = err.to_string();
        assert!(
            message.contains("PLUGIN_MAIL_ADDRESS_ALLOW"),
            "got: {message}"
        );
        assert!(message.contains("Not A Plugin"), "got: {message}");
    }
    /// `PLUGIN_HTTP_PRIVATE_ALLOW` unset keeps the allowlist empty: today's
    /// behaviour, no plugin reaches a private or loopback address (test h).
    #[test]
    fn plugin_http_private_allow_defaults_empty() {
        assert!(with_db(&[]).plugin_http_private_allow.is_empty());
    }

    /// A well-formed entry resolves and is carried on the config.
    #[test]
    fn plugin_http_private_allow_parses_a_valid_entry() {
        let config = with_db(&[(
            "PLUGIN_HTTP_PRIVATE_ALLOW",
            "trovato_cdn_purge@10.0.0.5:6081",
        )]);
        assert_eq!(config.plugin_http_private_allow.entries().len(), 1);
        assert_eq!(
            config.plugin_http_private_allow.entries()[0].plugin,
            "trovato_cdn_purge"
        );
    }

    /// A malformed entry refuses startup naming the variable and the entry
    /// (as `COOKIE_SECURE` does), rather than silently dropping it.
    #[test]
    fn plugin_http_private_allow_malformed_entry_refuses_startup() {
        let err = config_from(&[
            ("DATABASE_URL", "postgres://x"),
            ("PLUGIN_HTTP_PRIVATE_ALLOW", "not-even-an-entry"),
        ])
        .expect_err("a malformed entry must fail startup");
        let message = err.to_string();
        assert!(
            message.contains("PLUGIN_HTTP_PRIVATE_ALLOW"),
            "got: {message}"
        );
        assert!(message.contains("not-even-an-entry"), "got: {message}");
    }

    /// A missing port is refused, naming the variable.
    #[test]
    fn plugin_http_private_allow_missing_port_refuses_startup() {
        let err = config_from(&[
            ("DATABASE_URL", "postgres://x"),
            ("PLUGIN_HTTP_PRIVATE_ALLOW", "p1@10.0.0.5"),
        ])
        .expect_err("a missing port must fail startup");
        assert!(err.to_string().contains("PLUGIN_HTTP_PRIVATE_ALLOW"));
    }

    /// An unknown destination shape (neither an IP literal, a CIDR, nor a
    /// hostname) is refused, naming the variable.
    #[test]
    fn plugin_http_private_allow_unknown_shape_refuses_startup() {
        let err = config_from(&[
            ("DATABASE_URL", "postgres://x"),
            ("PLUGIN_HTTP_PRIVATE_ALLOW", "p1@not a hostname!!:80"),
        ])
        .expect_err("an unknown destination shape must fail startup");
        assert!(err.to_string().contains("PLUGIN_HTTP_PRIVATE_ALLOW"));
    }

    /// Point (g): a destination in link-local (including the cloud-metadata
    /// address), multicast, broadcast or unspecified space is refused at
    /// startup, naming the variable, whether named as a literal or a CIDR.
    #[test]
    fn plugin_http_private_allow_never_allowable_destinations_refuse_startup() {
        for bad in [
            "p1@169.254.169.254:80", // cloud metadata
            "p1@169.254.0.0/16:80",  // link-local CIDR
            "p1@224.0.0.1:80",       // multicast
            "p1@255.255.255.255:80", // broadcast
            "p1@0.0.0.0:80",         // unspecified
        ] {
            let err = config_from(&[
                ("DATABASE_URL", "postgres://x"),
                ("PLUGIN_HTTP_PRIVATE_ALLOW", bad),
            ])
            .expect_err(&format!("{bad} must fail startup"));
            let message = err.to_string();
            assert!(
                message.contains("PLUGIN_HTTP_PRIVATE_ALLOW"),
                "{bad}: got {message}"
            );
        }
    }

    /// Loopback and RFC 1918 destinations, in contrast, are exactly what the
    /// setting exists to allow, and must not be refused at startup.
    #[test]
    fn plugin_http_private_allow_loopback_and_private_destinations_start_up() {
        for good in ["p1@127.0.0.1:80", "p1@10.0.0.5:80", "p1@[fd00::1]:80"] {
            config_from(&[
                ("DATABASE_URL", "postgres://x"),
                ("PLUGIN_HTTP_PRIVATE_ALLOW", good),
            ])
            .unwrap_or_else(|e| panic!("{good} must start up, got: {e}"));
        }
    }

    /// `ENCRYPTION_KEY` as 64 hex characters or as base64, both decoding to
    /// the same 32 bytes.
    #[test]
    fn encryption_key_accepts_hex_or_base64() {
        let hex_key = "11".repeat(32);
        let config = with_db(&[("ENCRYPTION_KEY", &hex_key)]);
        assert_eq!(
            config.encryption_key.map(|k| *k.as_bytes()),
            Some([0x11u8; 32])
        );

        let b64_key = "ERERERERERERERERERERERERERERERERERERERERERE=";
        let config = with_db(&[("ENCRYPTION_KEY", b64_key)]);
        assert_eq!(
            config.encryption_key.map(|k| *k.as_bytes()),
            Some([0x11u8; 32])
        );
    }

    /// Present but not 32 bytes either way is a startup error, never a
    /// silently disabled feature.
    #[test]
    fn a_malformed_encryption_key_is_a_startup_error() {
        for bad in [
            "",
            "   ",
            "too-short",
            "11".repeat(31).as_str(),
            "not valid base64 at all!!",
        ] {
            let err = config_from(&[
                ("DATABASE_URL", "postgres://localhost/x"),
                ("ENCRYPTION_KEY", bad),
            ])
            .expect_err("a malformed ENCRYPTION_KEY must be a startup error");
            assert!(err.to_string().contains("ENCRYPTION_KEY"), "got: {err}");
        }
    }

    /// A config dump never shows the key.
    #[test]
    fn encryption_key_is_redacted_in_debug_output() {
        let hex_key = "ab".repeat(32);
        let config = with_db(&[("ENCRYPTION_KEY", &hex_key)]);
        let dump = format!("{config:?}");
        assert!(
            !dump.contains(&hex_key) && !dump.contains("171, 171"),
            "key leaked"
        );
        assert!(dump.contains("<redacted>"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod upload_ceiling_tests {
    use super::upload_ceiling_from;

    fn ceiling(value: Option<&str>) -> anyhow::Result<u64> {
        let value = value.map(str::to_string);
        upload_ceiling_from(&move |name| {
            assert_eq!(name, "UPLOAD_MAX_FILE_SIZE");
            value.clone()
        })
    }

    #[test]
    fn unset_is_ten_mebibytes() {
        assert_eq!(ceiling(None).unwrap(), 10 * 1024 * 1024);
        assert_eq!(ceiling(Some("  ")).unwrap(), 10 * 1024 * 1024);
    }

    #[test]
    fn bytes_and_suffixes_are_read() {
        assert_eq!(ceiling(Some("2048")).unwrap(), 2048);
        assert_eq!(ceiling(Some("64 KiB")).unwrap(), 64 * 1024);
        assert_eq!(ceiling(Some("30MiB")).unwrap(), 30 * 1024 * 1024);
        assert_eq!(ceiling(Some("1GiB")).unwrap(), 1024 * 1024 * 1024);
    }

    #[test]
    fn above_a_gibibyte_or_not_a_size_stops_startup_with_a_message() {
        let message = ceiling(Some("2 GiB")).unwrap_err().to_string();
        assert!(
            message.contains("UPLOAD_MAX_FILE_SIZE") && message.contains("1 GiB"),
            "{message}"
        );
        assert!(ceiling(Some("1025 MiB")).is_err());
        assert!(
            ceiling(Some("lots"))
                .unwrap_err()
                .to_string()
                .contains("UPLOAD_MAX_FILE_SIZE")
        );
        assert!(ceiling(Some("0")).is_err());
    }
}
