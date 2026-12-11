//! Creating a blog (BG4 part a), and adding a domain to one (BG44).
//!
//! [`create_blog`], called from both `trovato blog create` (the CLI) and the
//! admin screen a later part adds, is the one code path that inserts the
//! `tenant` row, its `tenant_domain` row(s), the `user_tenant` row for
//! the owner, the blog's seeded roles with the owner holding `owner`
//! (`services::blog_roles`), and bumps `CacheKind::TenantDomains` so a host-mode server
//! serves the new blog at once, with no restart.

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::tenant::{
    DEFAULT_TENANT_ID, RESERVED_LABELS, Tenant, TenantDomain, is_reserved_domain, normalize_host,
};

/// A blog just created: enough for a caller to report it or link to it.
#[derive(Debug, Clone)]
pub struct CreatedBlog {
    pub tenant: Tenant,
    pub primary_domain: Option<String>,
}

/// Create a blog: a tenant, its domain row(s), and the owner's membership.
///
/// `machine_name` must be a lowercase ASCII slug (letters, digits, `-`, `_`),
/// matching the constraint every other machine-name field in the kernel
/// already enforces. When `base_domain` is configured, the blog's primary
/// domain is `{machine_name}.{base_domain}`; `custom_domain`, if given, is
/// added as a second, non-primary row after the same reserved-host check the
/// admin screen and the CLI both call through here for.
pub async fn create_blog(
    pool: &PgPool,
    name: &str,
    machine_name: &str,
    owner_user_id: Uuid,
    base_domain: Option<&str>,
    network_host: Option<&str>,
    custom_domain: Option<&str>,
) -> Result<CreatedBlog> {
    create_blog_with_id(
        pool,
        None,
        name,
        machine_name,
        owner_user_id,
        base_domain,
        network_host,
        custom_domain,
    )
    .await
}

/// [`create_blog`], with the tenant id `id` when one is given, a random one
/// otherwise: `trovato generate --demo` writes the same ids on every run.
#[allow(clippy::too_many_arguments)] // create_blog's arguments plus the id
pub async fn create_blog_with_id(
    pool: &PgPool,
    id: Option<Uuid>,
    name: &str,
    machine_name: &str,
    owner_user_id: Uuid,
    base_domain: Option<&str>,
    network_host: Option<&str>,
    custom_domain: Option<&str>,
) -> Result<CreatedBlog> {
    if !is_valid_machine_name(machine_name) {
        bail!(
            "machine_name must be lowercase letters, digits, `-` or `_` \
             (got {machine_name:?})"
        );
    }

    // The primary hostname is `{machine_name}.{base_domain}`, and `_` is not
    // allowed in a public DNS label (a certificate authority refuses it).
    if base_domain.is_some() && machine_name.contains('_') {
        bail!(
            "machine_name {machine_name:?} names the blog's hostname and may not contain `_` \
             (use `-`)"
        );
    }
    if RESERVED_LABELS.contains(&machine_name) {
        bail!("{machine_name} is reserved and cannot name a blog");
    }
    let primary_domain = base_domain.map(|base| format!("{machine_name}.{base}"));
    if let (Some(primary), Some(network_host)) = (&primary_domain, network_host)
        && primary == network_host
    {
        bail!("{primary} is the network host and cannot be a blog's domain");
    }

    let custom_domain = custom_domain
        .map(|d| {
            let normalized =
                normalize_host(d).with_context(|| format!("{d} is not a valid hostname"))?;
            if is_reserved_domain(&normalized, base_domain, network_host) {
                bail!("{normalized} cannot be used as a custom domain");
            }
            Ok::<_, anyhow::Error>(normalized)
        })
        .transpose()?;

    if crate::models::User::find_by_id(pool, owner_user_id)
        .await?
        .is_none()
    {
        bail!("no such user: {owner_user_id}");
    }

    let mut tx = pool.begin().await?;

    let tenant = sqlx::query_as::<_, Tenant>(
        r#"
        INSERT INTO tenant (id, name, machine_name, status, created)
        VALUES (COALESCE($3, gen_random_uuid()), $1, $2, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT)
        RETURNING id, name, machine_name, status, created, data
        "#,
    )
    .bind(name)
    .bind(machine_name)
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .context("failed to create tenant (machine_name already taken?)")?;

    if let Some(hostname) = &primary_domain {
        sqlx::query(
            r#"
            INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created)
            VALUES (gen_random_uuid(), $1, $2, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT)
            "#,
        )
        .bind(tenant.id)
        .bind(hostname)
        .execute(&mut *tx)
        .await
        .context("failed to create the blog's primary domain (hostname already routed?)")?;
    }
    if let Some(hostname) = &custom_domain {
        sqlx::query(
            r#"
            INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created)
            VALUES (gen_random_uuid(), $1, $2, FALSE, EXTRACT(EPOCH FROM NOW())::BIGINT)
            "#,
        )
        .bind(tenant.id)
        .bind(hostname)
        .execute(&mut *tx)
        .await
        .context("failed to add the custom domain (already routed elsewhere?)")?;
    }

    sqlx::query(
        r#"
        INSERT INTO user_tenant (user_id, tenant_id, is_active, created)
        VALUES ($1, $2, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT)
        ON CONFLICT (user_id, tenant_id) DO UPDATE SET is_active = TRUE
        "#,
    )
    .bind(owner_user_id)
    .bind(tenant.id)
    .execute(&mut *tx)
    .await
    .context("failed to add the owner's membership")?;

    // The blog's own owner, author and moderator roles, the owner holding
    // the first (hosted tenancy part 8).
    crate::services::blog_roles::seed_blog_in(&mut tx, tenant.id, owner_user_id).await?;

    tx.commit().await?;

    crate::cache::generation::bump(crate::cache::generation::CacheKind::TenantDomains);

    Ok(CreatedBlog {
        tenant,
        primary_domain,
    })
}

/// Add `hostname` to the existing blog `machine_name` as a further,
/// non-primary domain, live without a restart, and return it normalised.
///
/// Refused when the name is reserved (`may_take`) or already routed,
/// naming the blog that holds it.
pub async fn add_domain(
    pool: &PgPool,
    machine_name: &str,
    hostname: &str,
    base_domain: Option<&str>,
    network_host: Option<&str>,
) -> Result<String> {
    let hostname =
        normalize_host(hostname).with_context(|| format!("{hostname} is not a valid hostname"))?;
    let tenant = Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .with_context(|| format!("no blog with machine name '{machine_name}'"))?;
    if !may_take(&hostname, tenant.id, base_domain, network_host) {
        bail!("{hostname} cannot be a domain of {machine_name}");
    }
    if let Some(taken) = TenantDomain::find_by_hostname(pool, &hostname).await? {
        let holder = Tenant::find_by_id(pool, taken.tenant_id)
            .await?
            .map_or_else(|| taken.tenant_id.to_string(), |t| t.machine_name);
        bail!("{hostname} is already a domain of {holder}");
    }
    sqlx::query(
        "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
         VALUES (gen_random_uuid(), $1, $2, FALSE, EXTRACT(EPOCH FROM NOW())::BIGINT)",
    )
    .bind(tenant.id)
    .bind(&hostname)
    .execute(pool)
    .await
    .with_context(|| format!("failed to add {hostname} (already routed elsewhere?)"))?;
    crate::cache::generation::bump(crate::cache::generation::CacheKind::TenantDomains);
    Ok(hostname)
}

/// Whether the blog `tenant` may take `hostname`: never a reserved name
/// ([`is_reserved_domain`]), except that the default blog, the network
/// itself, may take the `BASE_DOMAIN` apex so its front page answers there.
fn may_take(
    hostname: &str,
    tenant: Uuid,
    base_domain: Option<&str>,
    network_host: Option<&str>,
) -> bool {
    let apex_for_the_network = tenant == DEFAULT_TENANT_ID && base_domain == Some(hostname);
    // The apex skips the `BASE_DOMAIN` rule only: the network host and the
    // special-use names stay refused even when `BASE_DOMAIN` is one of them.
    let base_domain = if apex_for_the_network {
        None
    } else {
        base_domain
    };
    !is_reserved_domain(hostname, base_domain, network_host)
}

/// A machine name safe to use in a hostname label and as a `tenant.machine_name`.
fn is_valid_machine_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn machine_names_are_a_plain_lowercase_slug() {
        for ok in ["jibnotes", "my-blog", "blog_2"] {
            assert!(is_valid_machine_name(ok), "{ok} should be valid");
        }
        for bad in [
            "",
            "My-Blog",
            "-leading",
            "trailing-",
            "has space",
            "únïcode",
        ] {
            assert!(!is_valid_machine_name(bad), "{bad} should be invalid");
        }
    }

    #[test]
    fn only_the_default_blog_may_take_the_base_domain_apex() {
        let blog = Uuid::now_v7();
        for (hostname, tenant, base, allowed) in [
            ("trovato.blog", DEFAULT_TENANT_ID, "trovato.blog", true),
            ("trovato.blog", blog, "trovato.blog", false),
            ("trovato.site", DEFAULT_TENANT_ID, "trovato.blog", false),
            ("a.trovato.blog", DEFAULT_TENANT_ID, "trovato.blog", false),
            ("blog.example.org", blog, "trovato.blog", true),
            ("office.local", DEFAULT_TENANT_ID, "office.local", false),
            ("localhost", DEFAULT_TENANT_ID, "localhost", false),
        ] {
            assert_eq!(
                may_take(hostname, tenant, Some(base), Some("trovato.site")),
                allowed,
                "{hostname} on {tenant} under {base}"
            );
        }
    }
}
