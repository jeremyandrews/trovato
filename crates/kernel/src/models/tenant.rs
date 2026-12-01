//! Tenant model for multi-tenancy.
//!
//! Tenants isolate content, configuration, and users across multiple
//! sites on a single Trovato instance. Single-tenant installations use
//! the `DEFAULT_TENANT_ID` constant, which is seeded during installation.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

/// Default tenant UUID — deterministic constant matching the seeded row.
///
/// Follows the `LIVE_STAGE_ID` pattern: a well-known UUID that single-tenant
/// sites use for all content. Multi-tenant sites create additional tenants.
pub const DEFAULT_TENANT_ID: Uuid = Uuid::from_bytes([
    0x01, 0x93, 0xa5, 0xa0, // time_high + version
    0x00, 0x01, // time_mid
    0x70, 0x00, // time_low + variant
    0x80, 0x00, // clock_seq
    0x00, 0x00, 0x00, 0x00, 0x00, 0x01, // mac/host
]);

/// A tenant record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Tenant {
    /// Unique identifier.
    pub id: Uuid,

    /// Human-readable name.
    pub name: String,

    /// Machine name (URL-safe, unique).
    pub machine_name: String,

    /// Whether this tenant is active.
    pub status: bool,

    /// Unix timestamp when created.
    pub created: i64,

    /// Arbitrary tenant metadata.
    pub data: serde_json::Value,
}

impl Tenant {
    /// Find a tenant by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        sqlx::query_as::<_, Tenant>("SELECT * FROM tenant WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .context("failed to fetch tenant")
    }

    /// Find a tenant by machine name.
    pub async fn find_by_machine_name(pool: &PgPool, machine_name: &str) -> Result<Option<Self>> {
        sqlx::query_as::<_, Tenant>("SELECT * FROM tenant WHERE machine_name = $1")
            .bind(machine_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch tenant by machine name")
    }

    /// Create a tenant row.
    pub async fn create(pool: &PgPool, name: &str, machine_name: &str) -> Result<Self> {
        sqlx::query_as::<_, Tenant>(
            r#"
            INSERT INTO tenant (id, name, machine_name, status, created)
            VALUES (gen_random_uuid(), $1, $2, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT)
            RETURNING id, name, machine_name, status, created, data
            "#,
        )
        .bind(name)
        .bind(machine_name)
        .fetch_one(pool)
        .await
        .context("failed to create tenant")
    }
}

/// A hostname routed to a tenant (`tenant_domain`).
///
/// Looked up through the in-memory map built by [`crate::middleware::tenant`],
/// never per request.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct TenantDomain {
    /// Unique identifier.
    pub id: Uuid,
    /// The tenant this hostname routes to.
    pub tenant_id: Uuid,
    /// Normalised hostname (lowercase, no port, no trailing dot, IDNA-folded).
    pub hostname: String,
    /// Whether this is the tenant's primary domain (its derived `SITE_URL`).
    pub is_primary: bool,
    /// Unix timestamp when created.
    pub created: i64,
}

impl TenantDomain {
    /// Every row, for building the in-memory host map at startup or on a
    /// `CacheKind::TenantDomains` bump.
    pub async fn list_all(pool: &PgPool) -> Result<Vec<Self>> {
        sqlx::query_as::<_, TenantDomain>(
            "SELECT id, tenant_id, hostname, is_primary, created FROM tenant_domain",
        )
        .fetch_all(pool)
        .await
        .context("failed to list tenant domains")
    }

    /// Add a hostname for a tenant. Refuses a hostname already routed
    /// anywhere (the table's own unique index would refuse it too; this
    /// reports it as a normal error rather than a constraint violation).
    pub async fn create(
        pool: &PgPool,
        tenant_id: Uuid,
        hostname: &str,
        is_primary: bool,
    ) -> Result<Self> {
        if Self::find_by_hostname(pool, hostname).await?.is_some() {
            anyhow::bail!("{hostname} is already routed to a blog");
        }
        sqlx::query_as::<_, TenantDomain>(
            r#"
            INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created)
            VALUES (gen_random_uuid(), $1, $2, $3, EXTRACT(EPOCH FROM NOW())::BIGINT)
            RETURNING id, tenant_id, hostname, is_primary, created
            "#,
        )
        .bind(tenant_id)
        .bind(hostname)
        .bind(is_primary)
        .fetch_one(pool)
        .await
        .context("failed to create tenant domain")
    }

    /// Find the row for an already-normalised hostname, if any.
    pub async fn find_by_hostname(pool: &PgPool, hostname: &str) -> Result<Option<Self>> {
        sqlx::query_as::<_, TenantDomain>(
            "SELECT id, tenant_id, hostname, is_primary, created FROM tenant_domain WHERE hostname = $1",
        )
        .bind(hostname)
        .fetch_optional(pool)
        .await
        .context("failed to find tenant domain")
    }
}

/// Normalise a request's `Host` header (or an operator-supplied hostname) the
/// one way: lowercase, no port, no trailing dot, IDNA-folded to its ASCII
/// (punycode) form, so `café.example.com` and `xn--caf-dma.example.com`
/// normalise to the same string and match the same stored row.
///
/// `None` for an IP-literal host (`Host::Ipv4`/`Host::Ipv6`) or anything
/// `url::Host::parse` refuses: a tenant is never reached by IP address.
///
/// Reuses `url::Host::parse` (already a dependency, via the `url` crate's own
/// use of `idna`) rather than adding a new crate: it already lowercases and
/// IDNA-normalises a domain the same way a browser's URL bar does, which is
/// exactly the agreement this check needs with what a client actually sent.
pub fn normalize_host(raw: &str) -> Option<String> {
    let host = strip_port(raw.trim());
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() {
        return None;
    }
    match url::Host::parse(host) {
        Ok(url::Host::Domain(domain)) if !domain.is_empty() => Some(domain),
        _ => None,
    }
}

/// Strip a trailing `:port` from a `Host` header value, respecting the
/// bracket form of an IPv6 literal (`[::1]:3000`) so its own colons are not
/// mistaken for a port separator.
fn strip_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        return match rest.find(']') {
            Some(end) => &host[..=end],
            None => host,
        };
    }
    match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    }
}

/// Reserved hosts a custom domain may never be: the base domain itself, any
/// subdomain of it (those are created only through blog creation, never
/// registered as a second "custom" domain), the configured network host, and
/// a short list of names a browser or RFC 6761 already treats specially.
///
/// Lives in one place so there is one place to extend the reserved list, as
/// both the CLI and the admin screen call through it (`TenantService`).
pub fn is_reserved_domain(
    hostname: &str,
    base_domain: Option<&str>,
    network_host: Option<&str>,
) -> bool {
    const RESERVED: &[&str] = &["localhost", "www", "admin"];
    if let Some(base_domain) = base_domain
        && (hostname == base_domain || hostname.ends_with(&format!(".{base_domain}")))
    {
        return true;
    }
    if let Some(network_host) = network_host
        && hostname == network_host
    {
        return true;
    }
    RESERVED.contains(&hostname) || hostname.ends_with(".localhost") || hostname.ends_with(".local")
}

/// Labels a blog's machine name may not take, because `{label}.{BASE_DOMAIN}`
/// is a name a visitor reads as the network's own (`docs/design/
/// hosted-tenancy.md`, "`tenant_domain` table and domain management").
pub const RESERVED_LABELS: &[&str] = &["www", "admin"];

/// Tenant context resolved per request by the tenant middleware.
///
/// Stored in request extensions for downstream access.
#[derive(Debug, Clone)]
pub struct TenantContext {
    /// Tenant UUID.
    pub id: Uuid,

    /// Human-readable name.
    pub name: String,

    /// Machine name.
    pub machine_name: String,
}

impl TenantContext {
    /// Create the default tenant context for single-tenant installations.
    pub fn default_tenant() -> Self {
        Self {
            id: DEFAULT_TENANT_ID,
            name: "Default".to_string(),
            machine_name: "default".to_string(),
        }
    }
}
